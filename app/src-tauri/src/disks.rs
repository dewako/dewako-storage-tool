//! A fast disk list read straight from the disk drivers, without Windows' storage
//! management service. That service waits for every device, so one stalled USB drive
//! can hold up the whole list for a minute. Here each disk gets its own short time
//! limit, and a disk that does not answer is listed as not responding.
use serde_json::{Value, json};
use std::collections::HashSet;
use std::fs::File;
use std::sync::Mutex;
use std::sync::mpsc;
use std::time::Duration;

/// How long one disk or drive letter may take to answer.
const LIMIT: Duration = Duration::from_secs(3);
const MAX_DISKS: u32 = 64;

const IOCTL_STORAGE_QUERY_PROPERTY: u32 = 0x002D_1400;
const IOCTL_DISK_GET_DRIVE_GEOMETRY_EX: u32 = 0x0007_00A0;
const IOCTL_DISK_GET_DRIVE_LAYOUT_EX: u32 = 0x0007_0050;
const IOCTL_DISK_IS_WRITABLE: u32 = 0x0007_0024;
const IOCTL_VOLUME_GET_VOLUME_DISK_EXTENTS: u32 = 0x0056_0000;
const IOCTL_DISK_SET_DISK_ATTRIBUTES: u32 = 0x0007_C0F4;
const IOCTL_DISK_UPDATE_PROPERTIES: u32 = 0x0007_0140;

fn le32(b: &[u8], at: usize) -> u32 {
    b.get(at..at + 4)
        .map_or(0, |s| u32::from_le_bytes(s.try_into().unwrap_or_default()))
}
fn le64(b: &[u8], at: usize) -> u64 {
    b.get(at..at + 8)
        .map_or(0, |s| u64::from_le_bytes(s.try_into().unwrap_or_default()))
}

#[cfg(windows)]
mod sys {
    use std::ffi::c_void;
    use std::fs::{File, OpenOptions};
    use std::os::windows::fs::OpenOptionsExt;
    use std::os::windows::io::AsRawHandle;

    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn DeviceIoControl(
            device: *mut c_void,
            code: u32,
            input: *const c_void,
            input_size: u32,
            output: *mut c_void,
            output_size: u32,
            returned: *mut u32,
            overlapped: *mut c_void,
        ) -> i32;
    }

    #[link(name = "advapi32")]
    unsafe extern "system" {
        fn RegGetValueW(
            key: isize,
            subkey: *const u16,
            value: *const u16,
            flags: u32,
            kind: *mut u32,
            data: *mut c_void,
            size: *mut u32,
        ) -> i32;
    }

    pub fn ioctl(file: &File, code: u32, input: &[u8], output: usize) -> std::io::Result<Vec<u8>> {
        let mut out = vec![0u8; output];
        let mut returned = 0u32;
        // SAFETY: both buffers live for the whole call and their lengths are passed with them.
        let ok = unsafe {
            DeviceIoControl(
                file.as_raw_handle(),
                code,
                input.as_ptr().cast(),
                input.len() as u32,
                out.as_mut_ptr().cast(),
                out.len() as u32,
                &mut returned,
                std::ptr::null_mut(),
            )
        };
        if ok == 0 {
            return Err(std::io::Error::last_os_error());
        }
        out.truncate(returned as usize);
        Ok(out)
    }

    /// Opens a device only to ask it questions; needs no administrator rights.
    pub fn query_handle(path: &str) -> std::io::Result<File> {
        OpenOptions::new().access_mode(0).share_mode(7).open(path)
    }

    /// The volume Windows booted from, such as \Device\HarddiskVolume1.
    pub fn system_partition() -> Option<String> {
        let wide = |s: &str| s.encode_utf16().chain([0]).collect::<Vec<u16>>();
        let (key, value) = (wide(r"SYSTEM\Setup"), wide("SystemPartition"));
        let mut buffer = [0u16; 260];
        let mut size = (buffer.len() * 2) as u32;
        // SAFETY: the buffer and its size in bytes are passed together.
        let status = unsafe {
            RegGetValueW(
                0x8000_0002u32 as i32 as isize, // HKEY_LOCAL_MACHINE
                key.as_ptr(),
                value.as_ptr(),
                0x0000_0002, // RRF_RT_REG_SZ
                std::ptr::null_mut(),
                buffer.as_mut_ptr().cast(),
                &mut size,
            )
        };
        if status != 0 {
            return None;
        }
        let length = buffer.iter().position(|c| *c == 0).unwrap_or(0);
        Some(String::from_utf16_lossy(&buffer[..length]))
    }
}

/// Runs `work` on its own thread and gives up after `LIMIT`. A disk that is still busy
/// with an earlier question is not asked again, so stalled threads cannot pile up.
fn with_limit<T: Send + 'static>(key: String, work: impl FnOnce() -> T + Send + 'static) -> Option<T> {
    static BUSY: Mutex<Option<HashSet<String>>> = Mutex::new(None);
    let busy = || BUSY.lock().unwrap_or_else(|p| p.into_inner());
    if !busy().get_or_insert_with(HashSet::new).insert(key.clone()) {
        return None;
    }
    let (send, receive) = mpsc::channel();
    std::thread::spawn(move || {
        let result = work();
        if let Some(set) = busy().as_mut() {
            set.remove(&key);
        }
        let _ = send.send(result);
    });
    receive.recv_timeout(LIMIT).ok()
}

fn text_at(descriptor: &[u8], offset: u32) -> String {
    let start = offset as usize;
    if start == 0 || start >= descriptor.len() {
        return String::new();
    }
    let end = descriptor[start..]
        .iter()
        .position(|b| *b == 0)
        .map_or(descriptor.len(), |n| start + n);
    String::from_utf8_lossy(&descriptor[start..end]).trim().to_string()
}

fn bus_name(code: u32) -> &'static str {
    match code {
        1 => "SCSI",
        3 => "ATA",
        7 => "USB",
        8 => "RAID",
        10 => "SAS",
        11 => "SATA",
        12 => "SD",
        13 => "MMC",
        15 => "Virtual",
        17 => "NVMe",
        _ => "Other",
    }
}

/// What a disk's driver reports, before Windows-wide facts such as letters are added.
#[derive(Debug, Default, PartialEq)]
struct Facts {
    model: String,
    serial: String,
    bus: &'static str,
    size: u64,
    sector: u64,
    readonly: bool,
    style: &'static str,
    disk_id: String,
}

/// Decodes the drive descriptor, geometry and layout replies.
fn decode(descriptor: &[u8], geometry: &[u8], layout: Option<&[u8]>, writable: bool) -> Facts {
    let vendor = text_at(descriptor, le32(descriptor, 12));
    let product = text_at(descriptor, le32(descriptor, 16));
    let model = if vendor.is_empty() || product.starts_with(&vendor) {
        product
    } else {
        format!("{vendor} {product}")
    };
    let (style, disk_id) = match layout {
        Some(l) if le32(l, 0) == 0 => ("MBR", format!("{:08X}", le32(l, 8))),
        Some(l) if le32(l, 0) == 1 && l.len() >= 24 => (
            "GPT",
            l[8..24].iter().map(|b| format!("{b:02X}")).collect(),
        ),
        _ => ("RAW", String::new()),
    };
    Facts {
        model,
        serial: text_at(descriptor, le32(descriptor, 24)),
        bus: bus_name(le32(descriptor, 28)),
        size: le64(geometry, 24),
        sector: u64::from(le32(geometry, 20)),
        readonly: !writable,
        style,
        disk_id,
    }
}

#[cfg(windows)]
fn read_disk(number: u32) -> Option<Facts> {
    let disk = sys::query_handle(&format!(r"\\.\PhysicalDrive{number}")).ok()?;
    // StorageDeviceProperty, PropertyStandardQuery.
    let descriptor = sys::ioctl(&disk, IOCTL_STORAGE_QUERY_PROPERTY, &[0u8; 12], 1024).ok()?;
    // No geometry means no media, such as an empty card reader.
    let geometry = sys::ioctl(&disk, IOCTL_DISK_GET_DRIVE_GEOMETRY_EX, &[], 256).ok()?;
    let layout = sys::ioctl(&disk, IOCTL_DISK_GET_DRIVE_LAYOUT_EX, &[], 64 * 1024).ok();
    let writable = sys::ioctl(&disk, IOCTL_DISK_IS_WRITABLE, &[], 0).is_ok();
    Some(decode(&descriptor, &geometry, layout.as_deref(), writable))
}

/// The disks a volume lives on.
#[cfg(windows)]
fn volume_disks(path: &str) -> Option<Vec<u32>> {
    let volume = sys::query_handle(path).ok()?;
    let extents = sys::ioctl(&volume, IOCTL_VOLUME_GET_VOLUME_DISK_EXTENTS, &[], 8 + 24 * 32).ok()?;
    let count = le32(&extents, 0) as usize;
    Some((0..count).map(|i| le32(&extents, 8 + 24 * i)).collect())
}

/// Lists the disks, as a JSON array shaped like `partition::disk_layout`'s disks.
#[cfg(windows)]
pub fn list() -> Value {
    let disks: Vec<_> = (0..MAX_DISKS)
        .map(|n| (n, std::thread::spawn(move || with_limit(format!("disk {n}"), move || read_disk(n)))))
        .collect();
    let mut letters: Vec<(u32, String)> = Vec::new();
    let present = {
        #[link(name = "kernel32")]
        unsafe extern "system" {
            safe fn GetLogicalDrives() -> u32;
        }
        GetLogicalDrives()
    };
    let lookups: Vec<_> = (0..26u8)
        .filter(|i| present & (1 << i) != 0)
        .map(|i| {
            let letter = format!("{}:", char::from(b'A' + i));
            let path = format!(r"\\.\{letter}");
            (letter.clone(), std::thread::spawn(move || with_limit(letter, move || volume_disks(&path))))
        })
        .collect();
    for (letter, handle) in lookups {
        for disk in handle.join().ok().flatten().flatten().unwrap_or_default() {
            letters.push((disk, letter.clone()));
        }
    }

    // The disks holding Windows and its boot partition. If they cannot be found,
    // every disk counts as one, so nothing can be overwritten by mistake.
    let windows = std::env::var("SystemDrive").unwrap_or_else(|_| "C:".into());
    let boot = sys::system_partition().map(|p| format!(r"\\?\GLOBALROOT{p}"));
    let found = with_limit("system".into(), move || {
        let mut disks = volume_disks(&format!(r"\\.\{windows}"))?;
        if let Some(boot) = boot {
            disks.extend(volume_disks(&boot).unwrap_or_default());
        }
        Some(disks)
    })
    .flatten();

    let mut list = Vec::new();
    for (number, handle) in disks {
        let system = found.as_ref().is_none_or(|d| d.contains(&number));
        let facts = match handle.join().ok().flatten() {
            // Out of time. Listed so the user can see it, but locked.
            None => {
                list.push(json!({"number": number, "responding": false, "model": "", "id": "",
                    "size": 0, "sector": 0, "system": true, "readonly": true, "letters": []}));
                continue;
            }
            // No such disk, or no media in it.
            Some(None) => continue,
            Some(Some(facts)) => facts,
        };
        let mine: Vec<&String> = letters.iter().filter(|(d, _)| *d == number).map(|(_, l)| l).collect();
        list.push(json!({
            "number": number,
            "responding": true,
            "id": format!("{}|{}|{}", facts.serial, facts.size, facts.disk_id),
            "model": facts.model,
            "serial": facts.serial,
            "bus": facts.bus,
            "size": facts.size,
            "sector": facts.sector,
            "style": facts.style,
            "system": system,
            "readonly": facts.readonly,
            "letters": mine,
        }));
    }
    Value::Array(list)
}

#[cfg(not(windows))]
pub fn list() -> Value {
    Value::Array(Vec::new())
}

#[tauri::command(async)]
pub fn fast_disks() -> Value {
    list()
}

/// Takes a disk offline or back online until the next restart, through the handle
/// used to write it. Windows unmounts the disk's volumes while it is offline.
#[cfg(windows)]
pub fn set_offline(disk: &File, offline: bool) -> std::io::Result<()> {
    let mut input = [0u8; 40];
    input[..4].copy_from_slice(&40u32.to_le_bytes()); // Version = size; Persist = false
    input[8..16].copy_from_slice(&u64::from(offline).to_le_bytes());
    input[16..24].copy_from_slice(&1u64.to_le_bytes()); // DISK_ATTRIBUTE_OFFLINE
    sys::ioctl(disk, IOCTL_DISK_SET_DISK_ATTRIBUTES, &input, 0).map(|_| ())
}

/// Asks Windows to read the disk's partition table again.
#[cfg(windows)]
pub fn reread(disk: &File) -> std::io::Result<()> {
    sys::ioctl(disk, IOCTL_DISK_UPDATE_PROPERTIES, &[], 0).map(|_| ())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn descriptor(vendor: &str, product: &str, serial: &str, bus: u32) -> Vec<u8> {
        let mut d = vec![0u8; 40];
        let add = |d: &mut Vec<u8>, at: usize, text: &str| {
            if text.is_empty() {
                return;
            }
            let offset = d.len() as u32;
            d[at..at + 4].copy_from_slice(&offset.to_le_bytes());
            d.extend_from_slice(text.as_bytes());
            d.push(0);
        };
        add(&mut d, 12, vendor);
        add(&mut d, 16, product);
        add(&mut d, 24, serial);
        d[28..32].copy_from_slice(&bus.to_le_bytes());
        d
    }

    fn geometry(size: u64, sector: u32) -> Vec<u8> {
        let mut g = vec![0u8; 32];
        g[20..24].copy_from_slice(&sector.to_le_bytes());
        g[24..32].copy_from_slice(&size.to_le_bytes());
        g
    }

    #[test]
    fn a_gpt_disk_is_decoded() {
        let mut layout = vec![0u8; 48];
        layout[0] = 1;
        layout[8..24].copy_from_slice(&[0xAB; 16]);
        let facts = decode(
            &descriptor("", "Samsung SSD 970  ", " S123 ", 17),
            &geometry(512_110_190_592, 512),
            Some(&layout),
            true,
        );
        assert_eq!(
            facts,
            Facts {
                model: "Samsung SSD 970".into(),
                serial: "S123".into(),
                bus: "NVMe",
                size: 512_110_190_592,
                sector: 512,
                readonly: false,
                style: "GPT",
                disk_id: "AB".repeat(16),
            }
        );
    }

    #[test]
    fn mbr_raw_and_vendor_names_are_decoded() {
        let mut mbr = vec![0u8; 48];
        mbr[8..12].copy_from_slice(&0x6106_EAAEu32.to_le_bytes());
        let facts = decode(&descriptor("WD", "Elements", "", 7), &geometry(1000, 4096), Some(&mbr), false);
        assert_eq!((facts.model.as_str(), facts.bus), ("WD Elements", "USB"));
        assert_eq!((facts.style, facts.disk_id.as_str(), facts.readonly), ("MBR", "6106EAAE", true));
        let raw = decode(&descriptor("", "Blank", "", 99), &geometry(1, 512), None, true);
        assert_eq!((raw.style, raw.bus, raw.disk_id.as_str()), ("RAW", "Other", ""));
    }

    /// Prints this computer's disks and how long reading them took:
    /// `cargo test print_disks -- --ignored --nocapture`.
    #[test]
    #[ignore]
    fn print_disks() {
        let started = std::time::Instant::now();
        let disks = list();
        println!("{:.2}s", started.elapsed().as_secs_f64());
        for d in disks.as_array().unwrap() {
            println!("{d}");
        }
    }

    #[test]
    fn a_stalled_job_times_out_and_is_not_started_twice() {
        let slow = || std::thread::sleep(LIMIT + Duration::from_secs(1));
        assert_eq!(with_limit("test slow".into(), slow), None);
        // Still running, so a second request returns at once without starting another.
        let started = std::time::Instant::now();
        assert_eq!(with_limit("test slow".into(), || ()), None);
        assert!(started.elapsed() < Duration::from_millis(500));
        assert_eq!(with_limit("test quick".into(), || 7), Some(7));
    }
}
