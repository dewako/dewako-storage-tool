//! Partition changes made straight through the disk and volume drivers, without
//! Windows' storage service. That service asks every disk before it acts, so one
//! misbehaving drive anywhere can hold a simple delete up for a minute.
//!
//! Each change re-reads the partition table through the handle it writes with, and
//! refuses unless the disk and the partition are still exactly the ones checked.
#[cfg(windows)]
use crate::disks::{self, sys};
#[cfg(windows)]
use std::fs::File;

/// What the running change is doing, and since when, for the screen to show. A drive
/// that keeps resetting can make one step take minutes.
static STEP: std::sync::Mutex<Option<(String, std::time::Instant)>> = std::sync::Mutex::new(None);

pub fn step(text: Option<&str>) {
    *STEP.lock().unwrap_or_else(|p| p.into_inner()) = text.map(|t| (t.to_string(), std::time::Instant::now()));
}

/// The running step and the seconds it has taken so far.
pub fn current_step() -> Option<(String, u64)> {
    STEP.lock().unwrap_or_else(|p| p.into_inner()).as_ref().map(|(t, at)| (t.clone(), at.elapsed().as_secs()))
}

/// The partition a change is aimed at, as `partition::plan` checked it.
pub struct Target {
    pub disk: u32,
    pub number: u32,
    pub offset: u64,
    /// GPT `{guid}` or the MBR signature in decimal, from the checked layout.
    pub windows_id: String,
}

#[cfg(windows)]
const IOCTL_DISK_GET_DRIVE_LAYOUT_EX: u32 = 0x0007_0050;
#[cfg(windows)]
const IOCTL_DISK_SET_DRIVE_LAYOUT_EX: u32 = 0x0007_C054;
#[cfg(windows)]
const IOCTL_DISK_GET_DRIVE_GEOMETRY_EX: u32 = 0x0007_00A0;
const MIB: u64 = 1 << 20;
pub(crate) const HEAD: usize = 48;
pub(crate) const ENTRY: usize = 144;
/// The GPT type of an ordinary data partition, as it is stored on disk.
const BASIC_DATA: [u8; 16] = [
    0xA2, 0xA0, 0xD0, 0xEB, 0xE5, 0xB9, 0x33, 0x44, 0x87, 0xC0, 0x68, 0xB6, 0xB7, 0x26, 0x99, 0xC7,
];

pub(crate) fn le32(b: &[u8], at: usize) -> u32 {
    u32::from_le_bytes(b[at..at + 4].try_into().unwrap())
}
pub(crate) fn le64(b: &[u8], at: usize) -> u64 {
    u64::from_le_bytes(b[at..at + 8].try_into().unwrap())
}
fn put32(b: &mut [u8], at: usize, v: u32) {
    b[at..at + 4].copy_from_slice(&v.to_le_bytes());
}

pub(crate) fn gpt(layout: &[u8]) -> bool {
    le32(layout, 0) == 1
}

/// GPT `{guid}` or MBR signature in decimal, as `disks` reports it.
pub(crate) fn layout_id(layout: &[u8]) -> String {
    if gpt(layout) {
        format!("{{{}}}", crate::disks::guid(&layout[8..24]))
    } else {
        le32(layout, 8).to_string()
    }
}

/// Which entry of a raw layout is the target, after checking the disk is the same one.
pub(crate) fn find(layout: &[u8], target: &Target) -> Result<usize, String> {
    if layout.len() < HEAD || le32(layout, 0) > 1 {
        return Err("This disk has no partition table.".into());
    }
    if !layout_id(layout).eq_ignore_ascii_case(&target.windows_id) {
        return Err("The disk changed. Refresh and try again.".into());
    }
    let count = (le32(layout, 4) as usize).min((layout.len() - HEAD) / ENTRY);
    (0..count)
        .find(|&i| {
            let e = &layout[HEAD + ENTRY * i..];
            le32(e, 24) == target.number && le64(e, 8) == target.offset && le64(e, 16) > 0
        })
        .ok_or_else(|| "The partition changed. Refresh and try again.".into())
}

/// The table without entry `index`. GPT entries are simply left out; an MBR slot is
/// emptied in place, because MBR tables keep four slots.
pub(crate) fn without(layout: &[u8], index: usize) -> Result<Vec<u8>, String> {
    let mut out = layout.to_vec();
    let at = HEAD + ENTRY * index;
    if gpt(layout) {
        out.drain(at..at + ENTRY);
        put32(&mut out, 4, le32(layout, 4) - 1);
        for i in 0..le32(&out, 4) as usize {
            out[HEAD + ENTRY * i + 28] = 1; // RewritePartition
        }
    } else {
        if index >= 4 {
            return Err("Logical partitions inside an extended partition cannot be deleted here.".into());
        }
        out[at + 8..at + ENTRY].fill(0);
        out[at + 28] = 1;
    }
    Ok(out)
}


/// Where a new partition of `size` bytes goes (the largest gap when None): the first
/// gap it fits, starting on a 1 MiB boundary. `end` is where usable space ends.
fn place(layout: &[u8], end: u64, size: Option<u64>) -> Option<(u64, u64)> {
    let (start, end) = if gpt(layout) {
        (le64(layout, 24), le64(layout, 24) + le64(layout, 32))
    } else {
        (MIB, end)
    };
    let count = (le32(layout, 4) as usize).min((layout.len() - HEAD) / ENTRY);
    let mut used: Vec<(u64, u64)> = (0..count)
        .map(|i| &layout[HEAD + ENTRY * i..])
        .filter(|e| le64(e, 16) > 0)
        .map(|e| (le64(e, 8), le64(e, 8) + le64(e, 16)))
        .collect();
    used.sort();
    used.push((end, end));
    let (mut cursor, mut best) = (start, None::<(u64, u64)>);
    for (from, to) in used {
        let at = cursor.div_ceil(MIB) * MIB;
        let room = from.min(end).saturating_sub(at) / MIB * MIB;
        match size {
            Some(want) if room >= want => return Some((at, want)),
            None if room > best.map_or(0, |b| b.1) => best = Some((at, room)),
            _ => {}
        }
        cursor = cursor.max(to);
    }
    best.filter(|_| size.is_none())
}

/// The table with a new data partition for `fs` at `offset`, or None if the table is full.
pub(crate) fn with_new(layout: &[u8], offset: u64, length: u64, fs: &str, sector: u64, id: [u8; 16]) -> Option<Vec<u8>> {
    let mut out = layout.to_vec();
    let mut e = vec![0u8; ENTRY];
    e[8..16].copy_from_slice(&offset.to_le_bytes());
    e[16..24].copy_from_slice(&length.to_le_bytes());
    e[28] = 1; // RewritePartition
    if gpt(layout) {
        let count = le32(layout, 4);
        if count >= le32(layout, 40) {
            return None;
        }
        put32(&mut e, 0, 1);
        e[32..48].copy_from_slice(&BASIC_DATA);
        e[48..64].copy_from_slice(&id);
        let name: Vec<u8> = "Basic data partition".encode_utf16().flat_map(u16::to_le_bytes).collect();
        e[72..72 + name.len()].copy_from_slice(&name);
        out.truncate(HEAD + ENTRY * count as usize);
        out.extend(e);
        put32(&mut out, 4, count + 1);
    } else {
        // Primary slots only; MBR counts in 32-bit sectors.
        if (offset + length) / sector > u64::from(u32::MAX) {
            return None;
        }
        let slot = (0..4).find(|&i| le64(layout, HEAD + ENTRY * i + 16) == 0 && out.len() >= HEAD + ENTRY * (i + 1))?;
        e[32] = if fs == "FAT32" { 0x0C } else { 0x07 };
        e[34] = 1; // recognised
        put32(&mut e, 36, (offset / sector) as u32); // hidden sectors
        out[HEAD + ENTRY * slot..HEAD + ENTRY * (slot + 1)].copy_from_slice(&e);
    }
    Some(out)
}

/// Creates an ordinary data partition in free space, gives it a drive letter and
/// formats it. `size` None takes the largest free gap.
#[cfg(windows)]
pub fn create(disk_number: u32, windows_id: &str, size: Option<u64>, fs: &str, label: &str) -> Result<(), String> {
    create_in(disk_number, windows_id, size, None, fs, label)
}

/// Like `create`, at exactly `offset` with exactly `length` bytes, which must be free.
#[cfg(windows)]
pub fn create_at(disk_number: u32, windows_id: &str, offset: u64, length: u64, fs: &str, label: &str) -> Result<(), String> {
    create_in(disk_number, windows_id, Some(length), Some(offset), fs, label)
}

/// Whether [offset, offset + length) is inside the usable space and touches no partition.
pub(crate) fn free_at(layout: &[u8], end: u64, offset: u64, length: u64) -> bool {
    let (start, end) = if gpt(layout) { (le64(layout, 24), le64(layout, 24) + le64(layout, 32)) } else { (512, end) };
    if offset < start || offset + length > end {
        return false;
    }
    let count = (le32(layout, 4) as usize).min((layout.len() - HEAD) / ENTRY);
    (0..count)
        .map(|i| &layout[HEAD + ENTRY * i..])
        .filter(|e| le64(e, 16) > 0)
        .all(|e| offset + length <= le64(e, 8) || le64(e, 8) + le64(e, 16) <= offset)
}

#[cfg(windows)]
fn create_in(disk_number: u32, windows_id: &str, size: Option<u64>, at: Option<u64>, fs: &str, label: &str) -> Result<(), String> {
    let disk = open_disk(disk_number)?;
    let layout = read_layout(&disk)?;
    if layout.len() < HEAD || le32(&layout, 0) > 1 {
        return Err("Initialise the disk first.".into());
    }
    if !layout_id(&layout).eq_ignore_ascii_case(windows_id) {
        return Err("The disk changed. Refresh and try again.".into());
    }
    let geometry = sys::ioctl(&disk, IOCTL_DISK_GET_DRIVE_GEOMETRY_EX, &[], 256)
        .map_err(|e| format!("Could not read the disk size: {e}"))?;
    let (sector, end) = (u64::from(le32(&geometry, 20)), le64(&geometry, 24));
    let (offset, length) = match (at, size) {
        (Some(offset), Some(length)) if free_at(&layout, end, offset, length) => (offset, length),
        (Some(_), _) => return Err("That space is no longer free. Refresh and try again.".into()),
        (None, _) => place(&layout, end, size).ok_or("There is not enough free space in one piece.")?,
    };
    let changed = with_new(&layout, offset, length, fs, sector, crate::clone::random_guid())
        .ok_or("The partition table has no room for another partition.")?;
    let own = own_plan(fs, length, offset, sector, label)?;
    if let Some(plan) = &own {
        // Free space belongs to no volume, so the file system goes on before the partition.
        step(Some("Writing the file system"));
        disks::same_media(&disk).map_err(|e| format!("Could not write the file system: {e}."))?;
        let mut writer = disks::Checked(&disk);
        crate::fsformat::write(&mut writer, offset, plan).map_err(|e| format!("Could not write the file system: {e}."))?;
    }
    step(Some("Writing the partition table"));
    write_layout(&disk, disk_number, &changed)?;
    let target = added_at(&disk, &Target { disk: disk_number, number: 0, offset, windows_id: windows_id.to_string() })?;
    if own.is_some() {
        letters_later(target, Vec::new());
        return Ok(());
    }
    let (volume, letters) = wait_for_volume(&target, true)?;
    step(Some("Giving it a drive letter"));
    if letters.is_empty() {
        if let Some(letter) = sys::unused_letter() {
            let _ = sys::add_mount(&format!(r"{letter}:\"), &volume);
        }
    }
    format_volume(&disk, &target, fs, label)
}

/// The table with a new disk ID: a new GPT disk GUID, with a new unique GUID for each
/// partition too (Windows names a GPT volume by it, and gives a letter to only one of
/// two that match), or a new MBR signature. `fresh` gives each new GUID.
pub(crate) fn with_new_ids(layout: &[u8], fresh: &mut dyn FnMut() -> [u8; 16]) -> Vec<u8> {
    let mut out = layout.to_vec();
    if gpt(layout) {
        out[8..24].copy_from_slice(&fresh());
        let count = (le32(layout, 4) as usize).min((layout.len() - HEAD) / ENTRY);
        for i in 0..count {
            let at = HEAD + ENTRY * i;
            if le64(&out, at + 16) > 0 {
                out[at + 48..at + 64].copy_from_slice(&fresh());
            }
            out[at + 28] = 1; // RewritePartition
        }
    } else {
        // Never 0, which Windows treats as no signature.
        put32(&mut out, 8, le32(&fresh(), 0).max(1));
        let count = (le32(layout, 4) as usize).min((layout.len() - HEAD) / ENTRY);
        for i in 0..count {
            out[HEAD + ENTRY * i + 28] = 1;
        }
    }
    out
}

/// Brings an offline disk online. With `new_id` the disk first gets an ID of its own
/// (see `with_new_ids`): Windows keeps an exact copy offline while its original is
/// connected. Partitions and files are untouched. Data volumes that come up without a
/// drive letter get one.
#[cfg(windows)]
pub fn bring_online(disk_number: u32, windows_id: &str, new_id: bool) -> Result<(), String> {
    // Online without the read-only attribute lets Windows mount, and so write to, the
    // disk. Refused first of all for a disk that was not allowed; `open_disk` checks
    // the handle that writes again.
    disks::write_allowed(disk_number)?;
    if !new_id && crate::environment::is_winpe() && disks::online_twin(disk_number) {
        return Err("Another online disk has the same disk ID. Press Refresh and try again.".into());
    }
    let disk = open_disk(disk_number)?;
    let layout = read_layout(&disk)?;
    if layout.len() < HEAD || le32(&layout, 0) > 1 {
        return Err("This disk has no partition table.".into());
    }
    if !layout_id(&layout).eq_ignore_ascii_case(windows_id) {
        return Err("The disk changed. Refresh and try again.".into());
    }
    let layout = if new_id {
        step(Some("Giving the disk an ID of its own"));
        let changed = with_new_ids(&layout, &mut crate::clone::random_guid);
        write_layout(&disk, disk_number, &changed)?;
        let now = read_layout(&disk)?;
        if layout_id(&now) != layout_id(&changed) {
            return Err("Windows did not take the new disk ID.".into());
        }
        now
    } else {
        layout
    };
    step(Some("Bringing the disk online"));
    let _ = disks::reread(&disk);
    disks::set_offline(&disk, false).map_err(|e| format!("Windows kept the disk offline: {e}."))?;
    let _ = disks::reread(&disk);
    let id = layout_id(&layout);
    let count = (le32(&layout, 4) as usize).min((layout.len() - HEAD) / ENTRY);
    for i in 0..count {
        let e = &layout[HEAD + ENTRY * i..HEAD + ENTRY * (i + 1)];
        let data = if gpt(&layout) { e[32..48] == BASIC_DATA } else { [0x07, 0x0B, 0x0C, 0x0E].contains(&e[32]) };
        if le64(e, 16) > 0 && le32(e, 24) > 0 && data {
            letters_later(Target { disk: disk_number, number: le32(e, 24), offset: le64(e, 8), windows_id: id.clone() }, Vec::new());
        }
    }
    Ok(())
}

/// The raw entry `index` of a layout, to keep in the operation journal.
pub(crate) fn entry_bytes(layout: &[u8], index: usize) -> Vec<u8> {
    layout[HEAD + ENTRY * index..HEAD + ENTRY * (index + 1)].to_vec()
}

/// The table with `entry` (as `entry_bytes` gave it) added back at `offset`: appended
/// on GPT, keeping its type, unique GUID, name and attributes; in its first free primary
/// slot on MBR, keeping its type and boot flag. None if the table has no room.
pub(crate) fn with_entry(layout: &[u8], entry: &[u8], offset: u64, sector: u64) -> Option<Vec<u8>> {
    let mut e = entry.to_vec();
    e[8..16].copy_from_slice(&offset.to_le_bytes());
    e[24..28].fill(0);
    e[28] = 1; // RewritePartition
    let mut out = layout.to_vec();
    if gpt(layout) {
        let count = le32(layout, 4);
        if count >= le32(layout, 40) {
            return None;
        }
        out.truncate(HEAD + ENTRY * count as usize);
        out.extend(e);
        put32(&mut out, 4, count + 1);
        for i in 0..=count as usize {
            out[HEAD + ENTRY * i + 28] = 1;
        }
    } else {
        if (offset + le64(&e, 16)) / sector > u64::from(u32::MAX) {
            return None;
        }
        put32(&mut e, 36, (offset / sector) as u32); // hidden sectors
        let slot = (0..4).find(|&i| out.len() >= HEAD + ENTRY * (i + 1) && le64(&out, HEAD + ENTRY * i + 16) == 0)?;
        out[HEAD + ENTRY * slot..HEAD + ENTRY * (slot + 1)].copy_from_slice(&e);
    }
    Some(out)
}

/// Where partition `index` may grow to: the next partition's start, or where usable
/// space ends. MBR entries count sectors in 32 bits.
fn room_end(layout: &[u8], index: usize, disk_end: u64, sector: u64) -> u64 {
    let start = le64(layout, HEAD + ENTRY * index + 8);
    let limit = if gpt(layout) {
        le64(layout, 24) + le64(layout, 32)
    } else {
        disk_end.min(start + u64::from(u32::MAX) * sector)
    };
    let count = (le32(layout, 4) as usize).min((layout.len() - HEAD) / ENTRY);
    (0..count)
        .map(|i| &layout[HEAD + ENTRY * i..])
        .filter(|e| le64(e, 16) > 0 && le64(e, 8) > start)
        .map(|e| le64(e, 8))
        .fold(limit, u64::min)
}

/// The table with entry `index` given a new length.
pub(crate) fn with_length(layout: &[u8], index: usize, length: u64) -> Vec<u8> {
    let mut out = layout.to_vec();
    let at = HEAD + ENTRY * index;
    out[at + 16..at + 24].copy_from_slice(&length.to_le_bytes());
    out[at + 28] = 1; // RewritePartition
    out
}

#[cfg(windows)]
const IOCTL_DISK_GROW_PARTITION: u32 = 0x0007_C0D0;

/// Grows or shrinks an NTFS partition to `new_length` bytes while it stays mounted,
/// through the disk and NTFS drivers. Files in the space a shrink gives up are moved.
#[cfg(windows)]
pub fn resize(target: &Target, new_length: u64) -> Result<(), String> {
    resize_staged(target, new_length, &mut |_| Ok(()))
}

/// `resize`, telling `stage` each point after which the disk has changed: "fs-shrunk"
/// (NTFS is smaller, the partition not yet), "table-written" (the partition has its
/// new size), "fs-extended" (NTFS fills a grown partition). `stage` records it before
/// the next step starts.
#[cfg(windows)]
pub fn resize_staged(target: &Target, new_length: u64, stage: &mut dyn FnMut(&str) -> Result<(), String>) -> Result<(), String> {
    let disk = open_disk(target.disk)?;
    let layout = read_layout(&disk)?;
    let index = find(&layout, target)?;
    if !gpt(&layout) && index >= 4 {
        return Err("Logical partitions inside an extended partition cannot be resized here.".into());
    }
    let geometry = sys::ioctl(&disk, IOCTL_DISK_GET_DRIVE_GEOMETRY_EX, &[], 256)
        .map_err(|e| format!("Could not read the disk size: {e}"))?;
    let (sector, disk_end) = (u64::from(le32(&geometry, 20)), le64(&geometry, 24));
    let length = le64(&layout, HEAD + ENTRY * index + 16);
    let new_length = new_length / sector * sector;
    if is_exfat(&disk, target.offset, sector) {
        return exfat_resize(target, disk, &layout, index, sector, disk_end, new_length, stage);
    }
    let (volume, letters) = volume_on(target).ok_or("Windows has not mounted this partition, so it cannot be resized.")?;
    if new_length > length {
        let end = room_end(&layout, index, disk_end, sector);
        if target.offset + new_length > end {
            return Err(format!("There is room for at most {} MB.", (end - target.offset) >> 20));
        }
        step(Some("Growing the partition"));
        let mut request = [0u8; 16];
        put32(&mut request, 0, target.number);
        request[8..].copy_from_slice(&(new_length - length).to_le_bytes());
        disks::same_media(&disk).map_err(|e| format!("Could not grow the partition: {e}."))?;
        let volume = if sys::ioctl(&disk, IOCTL_DISK_GROW_PARTITION, &request, 0).is_err() {
            write_layout(&disk, target.disk, &with_length(&layout, index, new_length))?;
            stage("table-written")?;
            remount(target, &letters)?
        } else {
            let _ = disks::reread(&disk);
            stage("table-written")?;
            volume
        };
        step(Some("Growing the file system"));
        // NTFS writes through the volume: the drive must still hold the same medium.
        disks::same_media(&disk).map_err(|e| format!("Could not grow the file system: {e}."))?;
        crate::volresize::extend(&volume, new_length / sector)?;
        disks::same_media(&disk).map_err(|e| format!("The medium in the drive changed while the file system was being grown ({e}). Check the disk before using it."))?;
        stage("fs-extended")?;
    } else if new_length < length {
        step(Some("Preparing to shrink"));
        disks::same_media(&disk).map_err(|e| format!("Could not shrink the file system: {e}."))?;
        crate::volresize::shrink(&volume, new_length, &|s| step(Some(&s)))?;
        disks::same_media(&disk).map_err(|e| format!("The medium in the drive changed while the file system was being shrunk ({e}). Check the disk before using it."))?;
        stage("fs-shrunk")?;
        step(Some("Writing the partition table"));
        let fresh = read_layout(&disk)?;
        let index = find(&fresh, target)?;
        write_layout(&disk, target.disk, &with_length(&fresh, index, new_length))?;
        stage("table-written")?;
        remount(target, &letters)?;
    }
    if let Ok(now) = read_layout(&disk) {
        disks::note_layout(target.disk, &now);
    }
    Ok(())
}

/// Whether the partition at `offset` holds exFAT, as its boot sector says.
#[cfg(windows)]
pub(crate) fn is_exfat(disk: &File, offset: u64, sector: u64) -> bool {
    let mut boot = vec![0u8; sector.max(512) as usize];
    std::os::windows::fs::FileExt::seek_read(disk, &mut boot, offset).is_ok_and(|n| n >= 512) && &boot[3..11] == b"EXFAT   "
}

/// Resizes an exFAT partition, which Windows cannot do: the volume is taken offline and
/// its clusters, FAT, bitmap and directories are rewritten by `exfatresize`, then the
/// partition table changes. The file system goes first in both directions: when
/// growing, it is written into the free space after the partition (raw writes outside
/// any volume are allowed), so Windows never re-adds the volume half-way, and an
/// interrupted run leaves either the old file system in the old partition, with an undo
/// record, or the new one waiting only for its table entry. Each half is skipped when
/// already done, so running the same resize again finishes it.
#[cfg(windows)]
#[allow(clippy::too_many_arguments)]
fn exfat_resize(
    target: &Target,
    disk: File,
    layout: &[u8],
    index: usize,
    sector: u64,
    disk_end: u64,
    new_length: u64,
    stage: &mut dyn FnMut(&str) -> Result<(), String>,
) -> Result<(), String> {
    use crate::exfatresize as ex;
    if ex::pending().iter().any(|u| u.disk == target.disk) {
        return Err("An earlier exFAT resize on this disk was interrupted. Roll it back first (Partitions, the banner above the disks).".into());
    }
    let length = le64(layout, HEAD + ENTRY * index + 16);
    let letters = volume_on(target).map(|(_, l)| l).unwrap_or_default();
    let device = crate::storage::device::Disk { file: disks::duplicate(&disk).map_err(|e| e.to_string())?, length: disk_end, sector };
    let fs_length = |device: &crate::storage::device::Disk| -> Result<u64, String> {
        let boot = crate::storage::device::Device::read_span(device, target.offset, 512).map_err(|e| format!("Could not read the volume: {e}."))?;
        Ok(ex::geometry(&boot)?.length)
    };

    if new_length > length {
        let end = room_end(layout, index, disk_end, sector);
        if target.offset + new_length > end {
            return Err(format!("There is room for at most {} MB.", (end - target.offset) >> 20));
        }
    }
    let now = fs_length(&device)?;
    if now != new_length {
        // The volume is taken offline: raw writes inside a mounted volume are refused,
        // and nothing may change files while clusters move.
        step(Some("Taking the volume offline"));
        let lock = match volume_on(target) {
            Some((volume, _)) => {
                volume_back_online(&volume);
                Some(disks::lock_volume(&volume, true)?)
            }
            None => None,
        };
        step(Some("Reading the file system"));
        let v = ex::Vol { dev: &device, base: target.offset };
        let model = ex::load(&v)?;
        let plan = ex::plan(&model, new_length)?;
        let id = crate::clone::random_guid().iter().map(|b| format!("{b:02x}")).collect::<String>();
        let path = ex::undo_dir()?.join(format!("{id}.undo"));
        let mut undo = ex::Undo {
            id,
            disk_id: target.windows_id.clone(),
            disk: target.disk,
            offset: target.offset,
            what: format!("exFAT resize from {} MB to {} MB", now >> 20, new_length >> 20),
            time: std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0),
            ranges: Vec::new(),
        };
        if let Err(e) = ex::apply(&v, &plan, &mut undo, &path, &|s| step(Some(&s))) {
            if path.exists() {
                step(Some("Undoing the partial change"));
                return match ex::restore(&device, &path) {
                    Ok(()) => {
                        let _ = std::fs::remove_file(&path);
                        Err(format!("{e} The file system was put back as it was."))
                    }
                    Err(r) => Err(format!("{e} Putting it back failed too ({r}); roll it back from the Partitions tab.")),
                };
            }
            return Err(e);
        }
        drop(lock);
        stage(if new_length > now { "fs-extended" } else { "fs-shrunk" })?;
        // After a shrink the table changes only once Windows has the volume mounted
        // again, as for NTFS. (A grown exFAT mounts only once its partition is larger.)
        if let (Some((volume, _)), true) = (volume_on(target), new_length < length) {
            step(Some("Waiting for Windows to mount the volume"));
            let started = std::time::Instant::now();
            while started.elapsed() < std::time::Duration::from_secs(20)
                && !sys::volume(&volume).is_some_and(|(_, fs, _, _)| fs.eq_ignore_ascii_case("exFAT"))
            {
                std::thread::sleep(std::time::Duration::from_millis(250));
            }
        }
    }
    if new_length != length {
        step(Some(if new_length > length { "Growing the partition" } else { "Writing the partition table" }));
        let fresh = read_layout(&disk)?;
        let index = find(&fresh, target)?;
        write_layout(&disk, target.disk, &with_length(&fresh, index, new_length))
            .map_err(|e| format!("{e} The file system already has its new size: run the same resize again to finish."))?;
        stage("table-written")?;
        remount(target, &letters)?;
    } else if now != new_length {
        remount(target, &letters)?;
    }
    if let Ok(now) = read_layout(&disk) {
        disks::note_layout(target.disk, &now);
    }
    Ok(())
}

/// Windows refuses every write to the sectors of an offline volume ("device not ready"),
/// even through the disk: brings one that is offline back online. Asked first, since
/// bringing a hidden MBR volume "online" takes it offline instead.
#[cfg(windows)]
fn volume_back_online(volume: &str) -> bool {
    use std::os::windows::fs::OpenOptionsExt;
    const IS_OFFLINE: u32 = 0x0056_0010; // IOCTL_VOLUME_IS_OFFLINE: succeeds only when offline
    const ONLINE: u32 = 0x0056_C008; // IOCTL_VOLUME_ONLINE
    let Ok(handle) = std::fs::OpenOptions::new().read(true).write(true).share_mode(3).open(volume.trim_end_matches('\\')) else { return false };
    let offline = sys::ioctl(&handle, IS_OFFLINE, &[], 0).is_ok();
    #[cfg(test)]
    if offline {
        println!("        (the volume was offline: bringing it online)");
    }
    offline && sys::ioctl(&handle, ONLINE, &[], 0).is_ok()
}

/// Interrupted exFAT resizes, for the screen.
#[cfg(windows)]
pub fn exfat_pending() -> Vec<crate::exfatresize::Undo> {
    crate::exfatresize::pending()
}

/// Puts back what an interrupted exFAT resize changed, from its undo record, after
/// checking that the disk is the one it was taken from.
#[cfg(windows)]
pub fn exfat_rollback(id: &str) -> Result<String, String> {
    use crate::exfatresize as ex;
    let undo = ex::pending().into_iter().find(|u| u.id == id).ok_or("That undo record is gone.")?;
    let disk = open_disk(undo.disk)?;
    let layout = read_layout(&disk)?;
    if layout_id(&layout) != undo.disk_id {
        return Err(format!("Disk {} is not the disk this record was made on. Connect that disk and try again.", undo.disk));
    }
    let sector = sector_size(&disk)?;
    let geometry = sys::ioctl(&disk, IOCTL_DISK_GET_DRIVE_GEOMETRY_EX, &[], 256).map_err(|e| format!("Could not read the disk size: {e}"))?;
    let count = (le32(&layout, 4) as usize).min((layout.len() - HEAD) / ENTRY);
    let number = (0..count)
        .map(|i| &layout[HEAD + ENTRY * i..])
        .find(|e| le64(e, 16) > 0 && le64(e, 8) == undo.offset)
        .map(|e| le32(e, 24));
    let target = number.map(|number| Target { disk: undo.disk, number, offset: undo.offset, windows_id: undo.disk_id.clone() });
    let letters = target.as_ref().and_then(volume_on).map(|(_, l)| l).unwrap_or_default();
    let lock = match target.as_ref().and_then(volume_on) {
        Some((volume, _)) => {
            volume_back_online(&volume);
            Some(disks::lock_volume(&volume, true)?)
        }
        None => None,
    };
    let device = crate::storage::device::Disk { file: disks::duplicate(&disk).map_err(|e| e.to_string())?, length: le64(&geometry, 24), sector };
    let path = ex::undo_dir()?.join(format!("{}.undo", undo.id));
    ex::restore(&device, &path)?;
    drop(lock);
    std::fs::remove_file(&path).map_err(|e| format!("Rolled back, but the record could not be removed: {e}."))?;
    if let Some(target) = target {
        let _ = remount(&target, &letters);
    }
    Ok(format!("Rolled back: {}.", undo.what))
}

/// After a clone onto a larger disk: grows the disk's last partition into the free
/// space after it, once Windows has mounted it. Only NTFS can grow.
#[cfg(windows)]
pub fn grow_last(disk_number: u32) -> Result<String, String> {
    let started = std::time::Instant::now();
    let mut unmounted = false;
    loop {
        let disk = open_disk(disk_number)?;
        let layout = read_layout(&disk)?;
        let count = (le32(&layout, 4) as usize).min((layout.len() - HEAD) / ENTRY);
        let index = (0..count)
            .filter(|&i| {
                let e = &layout[HEAD + ENTRY * i..];
                le64(e, 16) > 0 && (gpt(&layout) || ![0x05, 0x0F, 0x85].contains(&e[32]))
            })
            .max_by_key(|&i| le64(&layout, HEAD + ENTRY * i + 8))
            .ok_or("the disk has no partitions.")?;
        let e = &layout[HEAD + ENTRY * index..];
        let target = Target { disk: disk_number, number: le32(e, 24), offset: le64(e, 8), windows_id: layout_id(&layout) };
        // Windows adds the volume before it recognizes the file system on it.
        // One it saw while the new table was settling can stay RAW: unmounting it once
        // makes Windows look at it again.
        let volume = volume_on(&target).map(|(volume, _)| volume);
        let fs = volume.as_deref().and_then(sys::volume).map(|(_, fs, _, _)| fs);
        if let (Some(volume), Some("RAW"), false) = (&volume, fs.as_deref(), unmounted) {
            use std::os::windows::fs::OpenOptionsExt;
            if let Ok(handle) = std::fs::OpenOptions::new().read(true).write(true).share_mode(3).open(volume.trim_end_matches('\\')) {
                let _ = sys::ioctl(&handle, 0x0009_0020, &[], 0); // FSCTL_DISMOUNT_VOLUME
            }
            unmounted = true;
        }
        if let Some(fs) = fs.clone().filter(|fs| !fs.eq_ignore_ascii_case("RAW")) {
            if !fs.eq_ignore_ascii_case("NTFS") {
                return Err(format!("it holds {fs}, and only NTFS can grow."));
            }
            let sector = sector_size(&disk)?;
            let geometry = sys::ioctl(&disk, IOCTL_DISK_GET_DRIVE_GEOMETRY_EX, &[], 256)
                .map_err(|e| format!("could not read the disk size: {e}"))?;
            let end = room_end(&layout, index, le64(&geometry, 24), sector);
            let length = (end - target.offset) / sector * sector;
            if length < le64(e, 16) + MIB {
                return Ok("There was no free space after the last partition to grow into.".into());
            }
            drop(disk);
            resize(&target, length)?;
            return Ok(format!("The last partition was grown to {:.1} GB.", length as f64 / 1e9));
        }
        if started.elapsed() > std::time::Duration::from_secs(60) {
            let seen = match (&volume, fs.as_deref()) {
                (None, _) => "it had no volume",
                (Some(_), None) => "its volume did not answer",
                (Some(_), Some(_)) => "its file system was not recognized",
            };
            return Err(format!("Windows did not mount it within a minute ({seen}). Extend it in the Partitions tab."));
        }
        drop(disk);
        std::thread::sleep(std::time::Duration::from_millis(500));
    }
}

/// After a clone converted the partition table: Windows treats the copy's partitions,
/// whose IDs it has never seen, as foreign and leaves their volumes hidden (MBR) or
/// offline (GPT), so none is mounted. Clears hidden and brings them online, as
/// diskpart's "attributes volume clear hidden" and "online volume" do. The target
/// disk must not be open: Windows refuses the change while it is.
#[cfg(windows)]
pub fn show_volumes(disk_number: u32) -> Result<(), String> {
    // Unhiding a partition changes the table through the volume.
    disks::write_allowed(disk_number)?;
    use std::os::windows::fs::OpenOptionsExt;
    const GET_ATTRIBUTES: u32 = 0x0056_0038; // IOCTL_VOLUME_GET_GPT_ATTRIBUTES
    const SET_ATTRIBUTES: u32 = 0x0056_0034; // IOCTL_VOLUME_SET_GPT_ATTRIBUTES
    const ONLINE: u32 = 0x0056_C008; // IOCTL_VOLUME_ONLINE
    const HIDDEN: u64 = 1 << 62;
    let started = std::time::Instant::now();
    let device = |number: u32| format!(r"\\?\GLOBALROOT\Device\Harddisk{disk_number}\Partition{number}");
    let open = |number: u32| std::fs::OpenOptions::new().read(true).write(true).share_mode(3).open(device(number));
    // A hidden volume has no name yet, so its device is what shows it was added.
    let (numbers, mbr) = loop {
        let layout = read_layout(&open_layout(disk_number)?)?;
        let count = (le32(&layout, 4) as usize).min((layout.len() - HEAD) / ENTRY);
        let numbers: Vec<u32> = (0..count)
            .map(|i| &layout[HEAD + ENTRY * i..])
            .filter(|e| le64(e, 16) > 0 && (gpt(&layout) || ![0x05, 0x0F, 0x85].contains(&e[32])))
            .map(|e| le32(e, 24))
            .collect();
        if !numbers.is_empty() && numbers.iter().all(|&n| open(n).is_ok()) {
            break (numbers, !gpt(&layout));
        }
        if started.elapsed() > std::time::Duration::from_secs(20) {
            return Err("Windows did not add the volumes within 20 seconds.".into());
        }
        std::thread::sleep(std::time::Duration::from_millis(500));
    };
    let mut refused = None;
    loop {
        for &number in &numbers {
            let Ok(volume) = open(number) else { continue };
            // Unhiding writes the table of whatever disk this very handle is on.
            disks::authorize_volume(&volume)?;
            if !mbr {
                // GPT: the volumes come up offline. On MBR they come up hidden, and
                // bringing a hidden one "online" takes it offline instead, after which
                // Windows refuses to clear hidden.
                let _ = sys::ioctl(&volume, ONLINE, &[], 0);
            }
            let Ok(attributes) = sys::ioctl(&volume, GET_ATTRIBUTES, &[], 8) else { continue };
            let attributes = u64::from_le_bytes(attributes[..8].try_into().unwrap_or_default());
            if attributes & HIDDEN != 0 {
                // VOLUME_SET_GPT_ATTRIBUTES_INFORMATION: the attributes, RevertOnClose = no,
                // ApplyToAllConnectedVolumes, which MBR disks require.
                let mut input = [0u8; 16];
                input[..8].copy_from_slice(&(attributes & !HIDDEN).to_le_bytes());
                input[9] = u8::from(mbr);
                refused = sys::ioctl(&volume, SET_ATTRIBUTES, &input, 0)
                    .err()
                    .map(|e| format!("could not clear the hidden attribute: {e}"));
            }
        }
        std::thread::sleep(std::time::Duration::from_millis(1000));
        if numbers.iter().all(|&n| sys::volume_name(&format!("{}\\", device(n))).is_some()) {
            return Ok(());
        }
        if started.elapsed() > std::time::Duration::from_secs(40) {
            return Err(refused.unwrap_or_else(|| "Windows did not mount them.".into()));
        }
    }
}

/// Windows takes a partition's volume away and adds it back when its table entry is
/// rewritten, and the drive letters do not always follow: waits for it and gives them back.
#[cfg(windows)]
pub(crate) fn remount(target: &Target, letters: &[String]) -> Result<String, String> {
    let (volume, _) = wait_for_volume(target, true)?;
    // Windows sometimes brings a re-added volume back offline: it then has no file
    // system and no letter until it is put online.
    if volume_back_online(&volume) {
        std::thread::sleep(std::time::Duration::from_millis(1500));
    }
    // It can also go offline a moment later: watch it for a few seconds.
    let started = std::time::Instant::now();
    while started.elapsed() < std::time::Duration::from_secs(4) {
        if volume_back_online(&volume) {
            std::thread::sleep(std::time::Duration::from_millis(1500));
        }
        std::thread::sleep(std::time::Duration::from_millis(250));
    }
    let given = volume_on(target).map(|(_, l)| l).unwrap_or_default();
    let mut back = !given.is_empty();
    for letter in letters.iter().filter(|l| !given.contains(l)) {
        back |= sys::add_mount(&format!(r"{letter}\"), &volume).is_ok();
    }
    // While the volume was away its letter was free, and another volume may have taken
    // it: a volume that had a letter still gets one.
    if !letters.is_empty() && !back {
        if let Some(letter) = sys::unused_letter() {
            let _ = sys::add_mount(&format!(r"{letter}:\"), &volume);
        }
    }
    Ok(volume)
}

/// Makes room on a full disk: shrinks the NTFS partition at `target` by `size` bytes
/// and creates a new partition of that size in the space it gave up.
#[cfg(windows)]
pub fn split(target: &Target, size: u64, fs: &str, label: &str) -> Result<(), String> {
    let layout = read_layout(&open_layout(target.disk)?)?;
    let index = find(&layout, target)?;
    let end = target.offset + le64(&layout, HEAD + ENTRY * index + 16);
    // The shrunk partition ends on a 1 MiB boundary, so the new one starts right there.
    let new_end = end.checked_sub(size).ok_or("That is larger than the partition.")? / MIB * MIB;
    if new_end <= target.offset + 16 * MIB {
        return Err("That leaves too little of the partition.".into());
    }
    resize(target, new_end - target.offset)?;
    create(target.disk, &target.windows_id, Some(size), fs, label)
}

/// A new or changed data partition gets its volume a moment after the table changes.
#[cfg(windows)]
pub(crate) fn wait_for_volume(target: &Target, show: bool) -> Result<(String, Vec<String>), String> {
    if show {
        step(Some("Waiting for Windows to add the volume"));
    }
    let started = std::time::Instant::now();
    loop {
        if let Some(found) = volume_on(target) {
            return Ok(found);
        }
        // Windows adds volumes one at a time, after it has finished removing any old one,
        // and a stalled drive elsewhere can hold that up for a minute or more.
        if started.elapsed() > std::time::Duration::from_secs(180) {
            return Err("Windows did not add the partition's volume within 3 minutes, so it is not formatted yet.                         Format it again once the drive answers."
                .into());
        }
        std::thread::sleep(std::time::Duration::from_millis(250));
    }
}

/// The file system this app writes itself for `fs`, or None to use Windows' formatter.
#[cfg(windows)]
fn own_plan(fs: &str, length: u64, offset: u64, sector: u64, label: &str) -> Result<Option<crate::fsformat::Plan>, String> {
    let random = crate::clone::random_guid();
    let serial = u32::from_le_bytes(random[..4].try_into().unwrap_or_default());
    match fs {
        "NTFS" => crate::ntfs::ntfs(length, offset, sector, label, u64::from_le_bytes(random[8..16].try_into().unwrap_or_default())).map(Some),
        "exFAT" => crate::fsformat::exfat(length, offset, sector, label, serial).map(Some),
        "FAT32" => crate::fsformat::fat32(length, offset, sector, label, serial).map(Some),
        _ => Ok(None),
    }
}

/// Once Windows has added the new volume, gives it back `letters`, or a free letter
/// if it had none and Windows gave it none either. Runs on its own thread, since a
/// stalled drive can hold the volume's arrival up for minutes.
#[cfg(windows)]
pub(crate) fn letters_later(target: Target, letters: Vec<String>) {
    std::thread::spawn(move || {
        let Ok((volume, _)) = wait_for_volume(&target, false) else { return };
        // Windows may give a new volume a letter of its own: wait a moment for it.
        std::thread::sleep(std::time::Duration::from_secs(2));
        let given = volume_on(&target).map(|(_, l)| l).unwrap_or_default();
        if letters.is_empty() {
            if given.is_empty() {
                if let Some(letter) = sys::unused_letter() {
                    let _ = sys::add_mount(&format!(r"{letter}:\"), &volume);
                }
            }
            return;
        }
        for letter in given.iter().filter(|l| !letters.contains(l)) {
            let _ = sys::remove_mount(&format!(r"{letter}\"));
        }
        for letter in letters.iter().filter(|l| !given.contains(l)) {
            let _ = sys::add_mount(&format!(r"{letter}\"), &volume);
        }
    });
}

#[cfg(windows)]
pub(crate) fn open_disk(number: u32) -> Result<File, String> {
    use std::os::windows::fs::OpenOptionsExt;
    #[cfg(test)]
    crate::disks::test_pause();
    let disk = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .share_mode(3)
        .open(format!(r"\\.\PhysicalDrive{number}"))
        .map_err(|e| crate::disks::disk_error("Could not open the disk", &e))?;
    disks::authorize(&disk, number)?;
    Ok(disk)
}

/// A handle that can only read, for looking at a table. Writing through it fails.
#[cfg(windows)]
pub(crate) fn open_layout(number: u32) -> Result<File, String> {
    use std::os::windows::fs::OpenOptionsExt;
    std::fs::OpenOptions::new()
        .read(true)
        .share_mode(3)
        .open(format!(r"\\.\PhysicalDrive{number}"))
        .map_err(|e| crate::disks::disk_error("Could not open the disk", &e))
}

#[cfg(windows)]
pub(crate) fn read_layout(disk: &File) -> Result<Vec<u8>, String> {
    sys::ioctl(disk, IOCTL_DISK_GET_DRIVE_LAYOUT_EX, &[], 64 * 1024)
        .map_err(|e| format!("Could not read the partition table: {e}"))
}

#[cfg(windows)]
/// Writes disk `number`'s partition table and records the result for the screen.
pub(crate) fn write_layout(disk: &File, number: u32, layout: &[u8]) -> Result<(), String> {
    disks::same_media(disk).map_err(|e| format!("Could not write the partition table: {e}."))?;
    sys::ioctl(disk, IOCTL_DISK_SET_DRIVE_LAYOUT_EX, layout, 0)
        .map_err(|e| format!("Could not write the partition table: {e}"))?;
    let _ = disks::reread(disk);
    if let Ok(now) = read_layout(disk) {
        disks::note_layout(number, &now);
    }
    Ok(())
}

/// The volume on a partition, as `\\?\Volume{...}\`, with its drive letters. Asks only
/// the partition's own device and Windows' mount manager, so no other drive, however
/// slow, can hold it up.
#[cfg(windows)]
pub(crate) fn volume_on(target: &Target) -> Option<(String, Vec<String>)> {
    let device = format!(r"\\?\GLOBALROOT\Device\Harddisk{}\Partition{}\", target.disk, target.number);
    let volume = sys::volume_name(&device)?;
    let letters = sys::volume_names()
        .into_iter()
        .find(|(path, _)| path.eq_ignore_ascii_case(&volume))
        .map(|(_, letters)| letters)
        .unwrap_or_default();
    Some((volume, letters))
}



#[cfg(windows)]
pub fn delete(target: &Target) -> Result<(), String> {
    let disk = open_disk(target.disk)?;
    let layout = read_layout(&disk)?;
    let index = find(&layout, target)?;
    let changed = without(&layout, index)?;
    // The volume is not unmounted first: removing the partition removes the volume and
    // its file system with it. Unmounting would make Windows ask every program watching
    // the volume first, which can take a minute while a misbehaving drive stalls them.
    if let Some((_, letters)) = volume_on(target) {
        for letter in letters {
            let _ = sys::remove_mount(&format!(r"{letter}\"));
        }
    }
    step(Some("Writing the partition table"));
    write_layout(&disk, target.disk, &changed)?;
    if find(&read_layout(&disk)?, target).is_ok() {
        return Err("Windows kept the partition. Refresh and try again.".into());
    }
    Ok(())
}


/// Formats the partition, quick, as an ordinary data partition.
///
/// The partition is replaced by a new one over exactly the same space, then the new
/// volume is formatted. Formatting the old volume in place makes Windows ask every
/// program watching it to let go first, which a storage service stalled by a misbehaving
/// drive can drag out to a minute; a new volume has no watchers yet. It also turns a
/// protected partition into an ordinary one that Windows mounts. Drive letters move
/// to the new volume.
#[cfg(windows)]
pub fn format(target: &Target, fs: &str, label: &str) -> Result<(), String> {
    let disk = open_disk(target.disk)?;
    let layout = read_layout(&disk)?;
    let index = find(&layout, target)?;
    let Ok(removed) = without(&layout, index) else {
        // A logical MBR partition: format it where it is.
        return format_volume(&disk, target, fs, label);
    };
    let length = le64(&layout, HEAD + ENTRY * index + 16);
    let letters = volume_on(target).map(|(_, l)| l).unwrap_or_default();
    for letter in &letters {
        let _ = sys::remove_mount(&format!(r"{letter}\"));
    }
    let sector = sector_size(&disk)?;
    // NTFS, exFAT and FAT32 are all written by this app while the partition is out of the
    // table, so no volume exists to lock. Windows' formatter is left for a logical MBR
    // partition formatted where it is, and is not used in the recovery environment.
    let own = own_plan(fs, length, target.offset, sector, label)?;
    step(Some("Replacing the partition"));
    write_layout(&disk, target.disk, &removed)?;
    let lost = |e: String| format!("{e} The old partition is gone: create a new one in the free space.");
    if let Some(plan) = &own {
        step(Some("Writing the file system"));
        disks::same_media(&disk).map_err(|e| format!("Could not write the file system: {e}."))?;
        let mut writer = disks::Checked(&disk);
        crate::fsformat::write(&mut writer, target.offset, plan)
            .map_err(|e| lost(format!("Could not write the file system: {e}.")))?;
    }
    let fresh = read_layout(&disk).map_err(lost)?;
    let added = with_new(&fresh, target.offset, length, fs, sector, crate::clone::random_guid())
        .ok_or_else(|| lost("The partition could not be created again.".into()))?;
    write_layout(&disk, target.disk, &added).map_err(lost)?;
    let new = added_at(&disk, target).map_err(lost)?;
    if own.is_some() {
        // Already formatted: Windows mounts it as it arrives. The letters follow then.
        letters_later(new, letters);
        return Ok(());
    }
    let (volume, _) = wait_for_volume(&new, true)?;
    for letter in &letters {
        let _ = sys::add_mount(&format!(r"{letter}\"), &volume);
    }
    format_volume(&disk, &new, fs, label)
}

/// The partition now at `target`'s offset, after Windows renumbered the table.
#[cfg(windows)]
pub(crate) fn added_at(disk: &File, target: &Target) -> Result<Target, String> {
    let after = read_layout(disk)?;
    let count = (le32(&after, 4) as usize).min((after.len() - HEAD) / ENTRY);
    let number = (0..count)
        .map(|i| &after[HEAD + ENTRY * i..])
        .find(|e| le64(e, 8) == target.offset && le64(e, 16) > 0)
        .map(|e| le32(e, 24))
        .ok_or("Windows did not add the partition.")?;
    Ok(Target { number, offset: target.offset, disk: target.disk, windows_id: target.windows_id.clone() })
}

#[cfg(windows)]
pub(crate) fn sector_size(disk: &File) -> Result<u64, String> {
    sys::ioctl(disk, IOCTL_DISK_GET_DRIVE_GEOMETRY_EX, &[], 256)
        .map(|g| u64::from(le32(&g, 20)))
        .map_err(|e| format!("Could not read the disk's sector size: {e}"))
}

/// Formats the partition's current volume, quick, with Windows' own formatter.
#[cfg(windows)]
fn format_volume(disk: &File, target: &Target, fs: &str, label: &str) -> Result<(), String> {
    crate::protect::formatter_offered(crate::environment::is_winpe())?;
    let (volume, letters) = wait_for_volume(target, true)?;
    // Windows' formatter needs a drive letter: lend one if the volume has none.
    let lent = match letters.first() {
        Some(_) => None,
        None => {
            let letter = sys::unused_letter().ok_or("No drive letter is free to format with.")?;
            let root = format!(r"{letter}:\");
            sys::add_mount(&root, &volume).map_err(|e| format!("Could not mount the partition to format it: {e}"))?;
            Some(root)
        }
    };
    let root = lent.clone().unwrap_or_else(|| format!(r"{}\", letters[0]));
    step(Some("Formatting with Windows' formatter"));
    // The formatter opens by letter, so this is only as late as the check can be made.
    disks::same_media(disk).map_err(|e| format!("Could not format: {e}."))?;
    let mut result = format_ex(&root, fs, label);
    if result.as_ref().is_err_and(|e| e == IN_USE) {
        // Open files: unmount the volume, which closes them, and try once more. Only
        // then, because closing that handle can wait half a minute on a stalled drive.
        result = disks::lock_volume(&volume, true).and_then(|held| {
            drop(held);
            format_ex(&root, fs, label)
        });
    }
    if let Some(root) = lent {
        let _ = sys::remove_mount(&root);
    }
    result
}

const IN_USE: &str = "The partition is in use. Close programs using it and try again.";

/// The result the formatter reported last, for the callback below.
#[cfg(windows)]
static OUTCOME: std::sync::Mutex<Option<Result<(), String>>> = std::sync::Mutex::new(None);

#[cfg(windows)]
extern "system" fn format_callback(command: u32, _action: u32, info: *mut std::ffi::c_void) -> u8 {
    let failure = match command {
        11 => {
            // DONE: the info is a BOOLEAN success flag.
            // SAFETY: fmifs passes a valid BOOLEAN pointer with DONE.
            let ok = !info.is_null() && unsafe { *(info as *const u8) } != 0;
            let mut outcome = OUTCOME.lock().unwrap_or_else(|p| p.into_inner());
            if outcome.is_none() {
                *outcome = Some(if ok { Ok(()) } else { Err("Windows could not format it.".into()) });
            }
            return 1;
        }
        6 => "Access was denied: another program is using the partition.",
        7 => "Windows cannot use that file system on this partition.",
        8 => IN_USE,
        9 => "Windows cannot quick-format this partition.",
        12 => "Windows refused that label.",
        16 | 17 => "The cluster size does not suit this partition.",
        18 => "The partition is too small for that file system.",
        19 => "The partition is too large for that file system.",
        20 => "There is no media in the drive.",
        _ => return 1,
    };
    let mut outcome = OUTCOME.lock().unwrap_or_else(|p| p.into_inner());
    outcome.get_or_insert(Err(failure.into()));
    1
}

#[cfg(windows)]
fn format_ex(volume: &str, fs: &str, label: &str) -> Result<(), String> {
    disks::authorize_path(volume)?;
    type FormatEx = unsafe extern "system" fn(
        root: *const u16,
        media: u32,
        fs: *const u16,
        label: *const u16,
        quick: i32,
        cluster: u32,
        callback: extern "system" fn(u32, u32, *mut std::ffi::c_void) -> u8,
    );
    let address = sys::system_function("fmifs.dll", "FormatEx").ok_or("Windows' formatter was not found.")?;
    // SAFETY: FormatEx in fmifs.dll has exactly this signature.
    let format_ex: FormatEx = unsafe { std::mem::transmute(address) };
    let (root, fs, label) = (sys::wide(volume), sys::wide(fs), sys::wide(label));
    *OUTCOME.lock().unwrap_or_else(|p| p.into_inner()) = None;
    // SAFETY: the strings are NUL-terminated and live for the call, which returns only
    // when formatting has finished. 12 is FMIFS_HARDDISK.
    unsafe { format_ex(root.as_ptr(), 12, fs.as_ptr(), label.as_ptr(), 1, 0, format_callback) };
    OUTCOME
        .lock()
        .unwrap_or_else(|p| p.into_inner())
        .take()
        .unwrap_or_else(|| Err("Windows' formatter gave no answer.".into()))
}

/// Gives the partition's volume `letter` (such as `F`), replacing any letter it has.
#[cfg(windows)]
pub fn set_letter(target: &Target, letter: &str) -> Result<(), String> {
    let (volume, letters) =
        volume_on(target).ok_or("This partition has no volume to give a letter.")?;
    for old in letters {
        let _ = sys::remove_mount(&format!(r"{old}\"));
    }
    sys::add_mount(&format!(r"{letter}:\"), &volume)
        .map_err(|e| format!("Could not assign {letter}: {e}."))
}

#[cfg(windows)]
pub fn remove_letter(target: &Target, letter: &str) -> Result<(), String> {
    let (_, letters) = volume_on(target).ok_or("This partition has no volume.")?;
    if !letters.iter().any(|l| l.eq_ignore_ascii_case(&format!("{letter}:"))) {
        return Err("The drive letter changed. Refresh and try again.".into());
    }
    sys::remove_mount(&format!(r"{letter}:\"))
        .map_err(|e| format!("Could not remove {letter}: {e}."))
}

#[cfg(not(windows))]
pub fn create(_: u32, _: &str, _: Option<u64>, _: &str, _: &str) -> Result<(), String> {
    Err("Only Windows is supported.".into())
}
#[cfg(not(windows))]
pub fn bring_online(_: u32, _: &str, _: bool) -> Result<(), String> {
    Err("Only Windows is supported.".into())
}
#[cfg(not(windows))]
pub fn show_volumes(_: u32) -> Result<(), String> {
    Err("Partitions can only be changed on Windows.".into())
}
#[cfg(not(windows))]
pub fn grow_last(_: u32) -> Result<String, String> {
    Err("Partitions can only be changed on Windows.".into())
}
#[cfg(not(windows))]
pub fn resize(_: &Target, _: u64) -> Result<(), String> {
    Err("Partitions can only be changed on Windows.".into())
}
#[cfg(not(windows))]
pub fn split(_: &Target, _: u64, _: &str, _: &str) -> Result<(), String> {
    Err("Partitions can only be changed on Windows.".into())
}
#[cfg(not(windows))]
pub fn exfat_pending() -> Vec<crate::exfatresize::Undo> {
    Vec::new()
}
#[cfg(not(windows))]
pub fn exfat_rollback(_: &str) -> Result<String, String> {
    Err("Partitions can only be changed on Windows.".into())
}
#[cfg(not(windows))]
pub fn delete(_: &Target) -> Result<(), String> {
    Err("Only Windows is supported.".into())
}
#[cfg(not(windows))]
pub fn format(_: &Target, _: &str, _: &str) -> Result<(), String> {
    Err("Only Windows is supported.".into())
}
#[cfg(not(windows))]
pub fn set_letter(_: &Target, _: &str) -> Result<(), String> {
    Err("Only Windows is supported.".into())
}
#[cfg(not(windows))]
pub fn remove_letter(_: &Target, _: &str) -> Result<(), String> {
    Err("Only Windows is supported.".into())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entry(gpt: bool, number: u32, offset: u64, size: u64) -> Vec<u8> {
        let mut e = vec![0u8; ENTRY];
        put32(&mut e, 0, u32::from(gpt));
        e[8..16].copy_from_slice(&offset.to_le_bytes());
        e[16..24].copy_from_slice(&size.to_le_bytes());
        put32(&mut e, 24, number);
        if gpt {
            e[32] = 0xA4; // some type that is not basic data
            e[64] = 1; // required
        } else {
            e[32] = 0x27;
            e[33] = 0x80;
        }
        e
    }

    fn table(gpt: bool, entries: &[Vec<u8>]) -> Vec<u8> {
        let mut t = vec![0u8; HEAD];
        put32(&mut t, 0, u32::from(gpt));
        put32(&mut t, 4, entries.len() as u32);
        if gpt {
            t[8..24].copy_from_slice(&BASIC_DATA);
        } else {
            put32(&mut t, 8, 0x1234_5678);
        }
        entries.iter().for_each(|e| t.extend(e));
        t
    }

    fn target(number: u32, offset: u64, id: &str) -> Target {
        Target { disk: 2, number, offset, windows_id: id.into() }
    }

    const GPT_ID: &str = "{ebd0a0a2-b9e5-4433-87c0-68b6b72699c7}";

    #[test]
    fn a_partition_grows_up_to_the_next_one_or_the_end() {
        let mib = MIB;
        let mut t = table(true, &[entry(true, 1, mib, 100 * mib), entry(true, 2, 300 * mib, 10 * mib)]);
        t[24..32].copy_from_slice(&(34 * 512u64).to_le_bytes());
        t[32..40].copy_from_slice(&(999 * mib).to_le_bytes());
        assert_eq!(room_end(&t, 0, 1 << 40, 512), 300 * mib);
        assert_eq!(room_end(&t, 1, 1 << 40, 512), 34 * 512 + 999 * mib);
        let m = table(false, &[entry(false, 1, mib, 100 * mib)]);
        assert_eq!(room_end(&m, 0, 500 * mib, 512), 500 * mib);
        let longer = with_length(&t, 0, 200 * mib);
        assert_eq!(le64(&longer, HEAD + 16), 200 * mib);
        assert_eq!(longer[HEAD + 28], 1);
        assert_eq!(le64(&longer, HEAD + ENTRY + 16), 10 * mib);
    }

    #[test]
    fn a_gpt_entry_is_removed_and_the_rest_kept() {
        let t = table(true, &[entry(true, 1, 1 << 20, 100 << 20), entry(true, 2, 101 << 20, 50 << 20)]);
        let i = find(&t, &target(1, 1 << 20, GPT_ID)).unwrap();
        let out = without(&t, i).unwrap();
        assert_eq!(le32(&out, 4), 1);
        assert_eq!(out.len(), HEAD + ENTRY);
        assert_eq!((le32(&out, HEAD + 24), le64(&out, HEAD + 8)), (2, 101 << 20));
        assert!(find(&out, &target(1, 1 << 20, GPT_ID)).is_err());
    }

    #[test]
    fn an_mbr_slot_is_emptied_in_place() {
        let blank = vec![0u8; ENTRY];
        let t = table(false, &[entry(false, 1, 1 << 20, 100 << 20), entry(false, 2, 101 << 20, 50 << 20), blank.clone(), blank]);
        let i = find(&t, &target(2, 101 << 20, "305419896")).unwrap();
        let out = without(&t, i).unwrap();
        assert_eq!(le32(&out, 4), 4);
        assert_eq!(le64(&out, HEAD + ENTRY + 16), 0);
        assert_eq!(out[HEAD + ENTRY + 32], 0);
        assert_eq!(out[HEAD + ENTRY + 28], 1);
        assert_eq!(le32(&out, HEAD + 24), 1, "the other partition is untouched");
    }

    #[test]
    fn a_changed_disk_or_partition_is_refused() {
        let t = table(true, &[entry(true, 1, 1 << 20, 100 << 20)]);
        assert!(find(&t, &target(1, 1 << 20, "{00000000-0000-0000-0000-000000000000}")).is_err());
        assert!(find(&t, &target(1, 2 << 20, GPT_ID)).is_err());
        assert!(find(&t, &target(2, 1 << 20, GPT_ID)).is_err());
        let blank = vec![0u8; ENTRY];
        let mbr = table(false, &[blank.clone(), blank.clone(), blank.clone(), blank, entry(false, 5, 9 << 20, 1 << 20)]);
        let i = find(&mbr, &target(5, 9 << 20, "305419896")).unwrap();
        assert!(without(&mbr, i).is_err(), "logical partitions are refused");
    }

    #[test]
    fn a_new_disk_id_changes_only_the_ids() {
        let mut t = table(true, &[entry(true, 1, 1 << 20, 100 << 20), entry(true, 2, 300 << 20, 100 << 20)]);
        t[8..24].copy_from_slice(&[1; 16]);
        let mut n = 0u8;
        let out = with_new_ids(&t, &mut || { n += 1; [n + 0x40; 16] });
        assert_eq!(out[8..24], [0x41; 16], "new disk GUID");
        for (i, id) in [(0, 0x42u8), (1, 0x43)] {
            let (a, b) = (&t[HEAD + ENTRY * i..HEAD + ENTRY * (i + 1)], &out[HEAD + ENTRY * i..HEAD + ENTRY * (i + 1)]);
            assert_eq!(b[48..64], [id; 16], "new partition GUID");
            assert_eq!(b[28], 1);
            // Offset, length, number, type and name stay.
            assert_eq!((&a[..28], &a[32..48], &a[64..]), (&b[..28], &b[32..48], &b[64..]));
        }
        let mut m = table(false, &[entry(false, 1, 1 << 20, 100 << 20)]);
        put32(&mut m, 8, 0x1234_5678);
        let out = with_new_ids(&m, &mut || [0; 16]);
        assert_eq!(le32(&out, 8), 1, "an MBR signature is never 0");
        assert_eq!(out[HEAD..HEAD + 28], m[HEAD..HEAD + 28]);
    }

    #[test]
    fn new_partitions_go_in_the_first_gap_that_fits_on_mib_boundaries() {
        let mut t = table(true, &[entry(true, 1, 1 << 20, 100 << 20), entry(true, 2, 300 << 20, 100 << 20)]);
        t[24..32].copy_from_slice(&17408u64.to_le_bytes()); // usable from LBA 34
        t[32..40].copy_from_slice(&((1000u64 << 20) - 17408 - 16896).to_le_bytes());
        put32(&mut t, 40, 128);
        assert_eq!(place(&t, 1000 << 20, Some(150 << 20)), Some((101 << 20, 150 << 20)));
        assert_eq!(place(&t, 1000 << 20, Some(250 << 20)), Some((400 << 20, 250 << 20)));
        assert_eq!(place(&t, 1000 << 20, None), Some((400 << 20, 599 << 20)), "the largest gap, whole MiB");
        assert_eq!(place(&t, 1000 << 20, Some(700 << 20)), None);
        let out = with_new(&t, 101 << 20, 150 << 20, "NTFS", 512, [7; 16]).unwrap();
        assert_eq!(le32(&out, 4), 3);
        let e = &out[HEAD + 2 * ENTRY..];
        assert_eq!((le64(e, 8), le64(e, 16), e[28]), (101 << 20, 150 << 20, 1));
        assert_eq!(e[32..48], BASIC_DATA);
        assert_eq!(e[48..64], [7; 16]);
    }

    #[test]
    fn a_new_mbr_partition_takes_a_free_primary_slot() {
        let blank = vec![0u8; ENTRY];
        let t = table(false, &[entry(false, 1, 1 << 20, 100 << 20), blank.clone(), blank.clone(), blank]);
        assert_eq!(place(&t, 500 << 20, None), Some((101 << 20, 399 << 20)));
        let out = with_new(&t, 101 << 20, 399 << 20, "FAT32", 512, [0; 16]).unwrap();
        let e = &out[HEAD + ENTRY..];
        assert_eq!((e[32], e[34], le32(e, 36)), (0x0C, 1, (101 << 20) / 512));
        assert_eq!(le32(&out, HEAD + 24), 1, "the first partition is untouched");
        let full = table(false, &[entry(false, 1, 1 << 20, 1 << 20), entry(false, 2, 2 << 20, 1 << 20),
            entry(false, 3, 3 << 20, 1 << 20), entry(false, 4, 4 << 20, 1 << 20)]);
        assert!(with_new(&full, 9 << 20, 1 << 20, "NTFS", 512, [0; 16]).is_none());
    }

}
