//! Disks, partitions and volumes read straight from the drivers, without Windows'
//! storage management service. That service rebuilds its picture of every device
//! whenever one changes, and waits for all of them: one USB drive that keeps resetting
//! makes any of its queries take about a minute. Here each disk and volume gets its own
//! short time limit, and one that does not answer is shown as not responding.
use serde_json::{Value, json};
use std::collections::{HashMap, HashSet};
use std::fs::File;
use std::sync::Mutex;
use std::sync::mpsc;
use std::time::Duration;

/// How long one disk or volume may take to answer.
const LIMIT: Duration = Duration::from_secs(3);
const MAX_DISKS: u32 = 64;
const MIB: u64 = 1 << 20;

const IOCTL_STORAGE_QUERY_PROPERTY: u32 = 0x002D_1400;
const IOCTL_DISK_GET_DRIVE_GEOMETRY_EX: u32 = 0x0007_00A0;
const IOCTL_DISK_GET_DRIVE_LAYOUT_EX: u32 = 0x0007_0050;
const IOCTL_DISK_IS_WRITABLE: u32 = 0x0007_0024;
const IOCTL_STORAGE_CHECK_VERIFY2: u32 = 0x002D_0800;
const IOCTL_VOLUME_GET_VOLUME_DISK_EXTENTS: u32 = 0x0056_0000;
const IOCTL_DISK_SET_DISK_ATTRIBUTES: u32 = 0x0007_C0F4;
const IOCTL_DISK_UPDATE_PROPERTIES: u32 = 0x0007_0140;
const IOCTL_DISK_GET_DISK_ATTRIBUTES: u32 = 0x0007_00F0;
const FSCTL_LOCK_VOLUME: u32 = 0x0009_0018;
const FSCTL_DISMOUNT_VOLUME: u32 = 0x0009_0020;
/// How long a slow disk's last answer is trusted.
const REMEMBER: Duration = Duration::from_secs(15 * 60);

fn le16(b: &[u8], at: usize) -> u16 {
    b.get(at..at + 2)
        .map_or(0, |s| u16::from_le_bytes(s.try_into().unwrap_or_default()))
}
fn le32(b: &[u8], at: usize) -> u32 {
    b.get(at..at + 4)
        .map_or(0, |s| u32::from_le_bytes(s.try_into().unwrap_or_default()))
}
fn le64(b: &[u8], at: usize) -> u64 {
    b.get(at..at + 8)
        .map_or(0, |s| u64::from_le_bytes(s.try_into().unwrap_or_default()))
}

/// A GUID in Windows' byte order, written the way Windows prints it.
pub(crate) fn guid(b: &[u8]) -> String {
    if b.len() < 16 {
        return String::new();
    }
    let tail: String = b[8..16].iter().map(|x| format!("{x:02x}")).collect();
    format!(
        "{:08x}-{:04x}-{:04x}-{}-{}",
        le32(b, 0),
        le16(b, 4),
        le16(b, 6),
        &tail[..4],
        &tail[4..]
    )
}

#[cfg(windows)]
pub(crate) mod sys {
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
        fn GetVolumeInformationW(
            root: *const u16,
            label: *mut u16,
            label_size: u32,
            serial: *mut u32,
            max_name: *mut u32,
            flags: *mut u32,
            fs: *mut u16,
            fs_size: u32,
        ) -> i32;
        fn GetDiskFreeSpaceExW(root: *const u16, available: *mut u64, total: *mut u64, free: *mut u64) -> i32;
        fn SetVolumeLabelW(root: *const u16, label: *const u16) -> i32;
        fn FindFirstVolumeW(name: *mut u16, length: u32) -> isize;
        fn FindNextVolumeW(find: isize, name: *mut u16, length: u32) -> i32;
        fn FindVolumeClose(find: isize) -> i32;
        fn GetVolumePathNamesForVolumeNameW(volume: *const u16, names: *mut u16, length: u32, needed: *mut u32) -> i32;
        fn GetVolumeNameForVolumeMountPointW(mount: *const u16, volume: *mut u16, length: u32) -> i32;
        fn SetVolumeMountPointW(mount: *const u16, volume: *const u16) -> i32;
        fn DeleteVolumeMountPointW(mount: *const u16) -> i32;
        fn LoadLibraryW(name: *const u16) -> isize;
        safe fn GetLogicalDrives() -> u32;
        pub(super) fn GetDriveTypeW(root: *const u16) -> u32;
        fn GetProcAddress(module: isize, name: *const u8) -> *const c_void;
        fn QueryDosDeviceW(name: *const u16, target: *mut u16, length: u32) -> u32;
    }

    /// The physical disk numbers Windows has right now. This only looks names up in
    /// Windows' object table, so it sends nothing to any disk and cannot stall on one,
    /// and a disk number left over from a drive that reset is not among them.
    pub fn disk_numbers(below: u32) -> Vec<u32> {
        let mut target = [0u16; 512];
        (0..below)
            .filter(|n| {
                let name = wide(&format!("PhysicalDrive{n}"));
                // SAFETY: the name is NUL-terminated; the buffer is passed with its length.
                unsafe { QueryDosDeviceW(name.as_ptr(), target.as_mut_ptr(), target.len() as u32) != 0 }
            })
            .collect()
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

    /// The volume, as `\\?\Volume{...}\`, that a path such as a partition device leads to.
    pub fn volume_name(path: &str) -> Option<String> {
        let path = wide(path);
        let mut name = [0u16; 64];
        // SAFETY: the path is NUL-terminated; the buffer is passed with its length.
        let ok = unsafe { GetVolumeNameForVolumeMountPointW(path.as_ptr(), name.as_mut_ptr(), name.len() as u32) };
        (ok != 0).then(|| text(&name))
    }

    /// Gives a volume such as `\?\Volume{...}\` the root `E:\`.
    pub fn add_mount(root: &str, volume: &str) -> std::io::Result<()> {
        let (root, volume) = (wide(root), wide(volume));
        // SAFETY: both strings are NUL-terminated and live for the call.
        if unsafe { SetVolumeMountPointW(root.as_ptr(), volume.as_ptr()) } == 0 {
            return Err(std::io::Error::last_os_error());
        }
        Ok(())
    }

    /// Removes a drive letter or folder mount such as `E:\`. The volume itself stays.
    pub fn remove_mount(root: &str) -> std::io::Result<()> {
        let root = wide(root);
        // SAFETY: the string is NUL-terminated and lives for the call.
        if unsafe { DeleteVolumeMountPointW(root.as_ptr()) } == 0 {
            return Err(std::io::Error::last_os_error());
        }
        Ok(())
    }

    /// Every drive letter in use, local or network.
    pub fn used_letters() -> Vec<String> {
        let used = GetLogicalDrives();
        (0..26u8).filter(|i| used & (1 << i) != 0).map(|i| char::from(b'A' + i).to_string()).collect()
    }

    /// A drive letter nothing uses, local or network, from Z down to D.
    pub fn unused_letter() -> Option<char> {
        let used = GetLogicalDrives();
        (3..26u8).rev().find(|i| used & (1 << i) == 0).map(|i| char::from(b'A' + i))
    }

    /// The address of `function` in the system library `library`, loaded once and kept.
    pub fn system_function(library: &str, function: &str) -> Option<*const c_void> {
        let library = wide(library);
        let function: Vec<u8> = function.bytes().chain([0]).collect();
        // SAFETY: both names are NUL-terminated; a library loaded here is never freed,
        // so the returned address stays valid.
        unsafe {
            let module = LoadLibraryW(library.as_ptr());
            if module == 0 {
                return None;
            }
            let address = GetProcAddress(module, function.as_ptr());
            (!address.is_null()).then_some(address)
        }
    }

    pub fn wide(s: &str) -> Vec<u16> {
        s.encode_utf16().chain([0]).collect()
    }
    fn text(buffer: &[u16]) -> String {
        let length = buffer.iter().position(|c| *c == 0).unwrap_or(buffer.len());
        String::from_utf16_lossy(&buffer[..length])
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

    /// Like `ioctl`, but an answer that did not fit (ERROR_MORE_DATA) is returned as far
    /// as it goes, with `true`, so the caller can ask for the rest.
    pub fn ioctl_more(file: &File, code: u32, input: &[u8], output: usize) -> std::io::Result<(Vec<u8>, bool)> {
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
        let more = ok == 0 && std::io::Error::last_os_error().raw_os_error() == Some(234);
        if ok == 0 && !more {
            return Err(std::io::Error::last_os_error());
        }
        out.truncate(returned as usize);
        Ok((out, more))
    }

    /// Opens a device only to ask it questions; needs no administrator rights.
    pub fn query_handle(path: &str) -> std::io::Result<File> {
        OpenOptions::new().access_mode(0).share_mode(7).open(path)
    }

    /// The volume Windows booted from, such as \Device\HarddiskVolume1.
    pub fn system_partition() -> Option<String> {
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
        (status == 0).then(|| text(&buffer))
    }

    /// Every volume as `\\?\Volume{...}\`, with its drive letters such as `D:`. This asks
    /// only Windows' mount manager, never a disk, so it cannot stall on one.
    pub fn volume_names() -> Vec<(String, Vec<String>)> {
        let mut found = Vec::new();
        let mut name = [0u16; 64];
        // SAFETY: the buffer is passed with its length in characters.
        let find = unsafe { FindFirstVolumeW(name.as_mut_ptr(), name.len() as u32) };
        if find == -1 {
            return found;
        }
        loop {
            let volume = text(&name);
            let mut paths = vec![0u16; 1024];
            let mut needed = 0u32;
            let path = wide(&volume);
            // SAFETY: the buffer is passed with its length in characters.
            let ok = unsafe {
                GetVolumePathNamesForVolumeNameW(path.as_ptr(), paths.as_mut_ptr(), paths.len() as u32, &mut needed)
            };
            let letters = if ok == 0 {
                Vec::new()
            } else {
                paths
                    .split(|c| *c == 0)
                    .map(String::from_utf16_lossy)
                    .take_while(|p| !p.is_empty())
                    .filter(|p| p.len() == 3 && p.ends_with(":\\"))
                    .map(|p| p[..2].to_string())
                    .collect()
            };
            found.push((volume, letters));
            // SAFETY: as above.
            if unsafe { FindNextVolumeW(find, name.as_mut_ptr(), name.len() as u32) } == 0 {
                break;
            }
        }
        // SAFETY: `find` came from FindFirstVolumeW.
        unsafe { FindVolumeClose(find) };
        found
    }

    /// Label, file system, size and free bytes of a volume root such as `D:\`.
    pub fn volume(root: &str) -> Option<(String, String, u64, u64)> {
        let root = wide(root);
        let (mut label, mut fs) = ([0u16; 261], [0u16; 261]);
        // SAFETY: every buffer is passed with its length in characters.
        let named = unsafe {
            GetVolumeInformationW(
                root.as_ptr(),
                label.as_mut_ptr(),
                label.len() as u32,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                fs.as_mut_ptr(),
                fs.len() as u32,
            )
        };
        if named == 0 {
            return None;
        }
        let (mut available, mut total, mut free) = (0u64, 0u64, 0u64);
        // SAFETY: the three outputs are plain integers owned by this frame.
        unsafe { GetDiskFreeSpaceExW(root.as_ptr(), &mut available, &mut total, &mut free) };
        Some((text(&label), text(&fs), total, free))
    }

    /// What the volume says about writing; a question that fails stays unanswered.
    pub fn volume_state(root: &str) -> crate::protect::VolumeState {
        let root = wide(root);
        let (mut name, mut fs) = ([0u16; 64], [0u16; 32]);
        let (mut serial, mut longest, mut flags) = (0u32, 0u32, 0u32);
        // SAFETY: a NUL-terminated root; buffers are passed with their lengths.
        let ok = unsafe { GetVolumeInformationW(root.as_ptr(), name.as_mut_ptr(), 64, &mut serial, &mut longest, &mut flags, fs.as_mut_ptr(), 32) };
        let query = if ok != 0 { Ok(flags) } else { Err(std::io::Error::last_os_error().raw_os_error().unwrap_or(0)) };
        crate::protect::volume_state(query)
    }

    /// The kernel name of what a handle is open on: for a disk, the device object
    /// Windows made when it arrived (`\Device\Harddisk5\DR351`). Asked of the handle,
    /// so it cannot answer for a disk that took over the number.
    pub fn handle_name(file: &File) -> Option<String> {
        #[link(name = "ntdll")]
        unsafe extern "system" {
            fn NtQueryObject(handle: *mut c_void, class: u32, info: *mut c_void, length: u32, returned: *mut u32) -> i32;
        }
        // ObjectNameInformation: a UNICODE_STRING (length, maximum, pointer) and its text.
        let mut buffer = [0u64; 256];
        let mut returned = 0u32;
        // SAFETY: the buffer is 8-byte aligned and passed with its size in bytes.
        let status = unsafe {
            NtQueryObject(file.as_raw_handle().cast(), 1, buffer.as_mut_ptr().cast(), std::mem::size_of_val(&buffer) as u32, &mut returned)
        };
        let length = (buffer[0] & 0xFFFF) as usize / 2;
        if status != 0 || length == 0 {
            return None;
        }
        let at = buffer[1] as *const u16;
        // SAFETY: on success the string's pointer and length lie inside `buffer`.
        Some(String::from_utf16_lossy(unsafe { std::slice::from_raw_parts(at, length) }))
    }

    /// The mount point of the volume `path` is on, such as `D:\` or a volume name.
    pub fn volume_root(path: &str) -> Option<String> {
        #[link(name = "kernel32")]
        unsafe extern "system" {
            fn GetVolumePathNameW(file: *const u16, root: *mut u16, length: u32) -> i32;
        }
        if path.starts_with(r"\\?\Volume{") {
            return Some(path.to_string());
        }
        let mut root = [0u16; 260];
        let name = wide(path);
        // SAFETY: a NUL-terminated name; the buffer is passed with its length.
        (unsafe { GetVolumePathNameW(name.as_ptr(), root.as_mut_ptr(), root.len() as u32) } != 0).then(|| text(&root)).filter(|r| !r.is_empty())
    }

    pub fn set_label(root: &str, label: &str) -> std::io::Result<()> {
        let (root, label) = (wide(root), wide(label));
        // SAFETY: both strings are NUL-terminated and live for the call.
        if unsafe { SetVolumeLabelW(root.as_ptr(), label.as_ptr()) } == 0 {
            return Err(std::io::Error::last_os_error());
        }
        Ok(())
    }
}

/// The name of a file system Windows does not read, from the partition's first bytes,
/// or "" (also when the disk does not answer in time).
fn foreign_at(number: u32, offset: u64, size: u64) -> String {
    #[cfg(windows)]
    {
        let read = move || -> Option<&'static str> {
            let disk = crate::storage::engine::open_read(number).ok()?;
            let length = (crate::storage::fs::FOREIGN_HEAD as u64).min(size) / disk.sector.max(1) * disk.sector.max(1);
            let head = crate::storage::device::Device::read_span(&disk, offset, length as usize).ok()?;
            match crate::storage::fs::detect(head.get(..512)?) {
                crate::storage::fs::FsKind::Unknown => crate::storage::fs::foreign_name(&head),
                known => Some(known.name()),
            }
        };
        with_limit(format!("foreign {number} {offset}"), read).flatten().unwrap_or("").to_string()
    }
    #[cfg(not(windows))]
    {
        let _ = (number, offset, size);
        String::new()
    }
}

/// Runs `work` on its own thread and gives up after `LIMIT`. Something that is still busy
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

/// Runs several jobs at once, each with its own time limit.
fn all_with_limit<T: Send + 'static>(
    jobs: Vec<(String, Box<dyn FnOnce() -> T + Send + 'static>)>,
) -> Vec<Option<T>> {
    let handles: Vec<_> = jobs
        .into_iter()
        .map(|(key, work)| std::thread::spawn(move || with_limit(key, work)))
        .collect();
    handles.into_iter().map(|h| h.join().ok().flatten()).collect()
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

/// The names Get-PhysicalDisk uses, which the rest of the app expects.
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
        15 => "File Backed Virtual",
        16 => "Storage Spaces",
        17 => "NVMe",
        18 => "SCM",
        19 => "UFS",
        _ => "Unknown",
    }
}

/// The type names Get-Partition uses, which the partition checks rely on.
fn gpt_kind(type_guid: &str) -> &'static str {
    match type_guid {
        "ebd0a0a2-b9e5-4433-87c0-68b6b72699c7" => "Basic",
        "e3c9e316-0b5c-4db8-817d-f92df00215ae" => "Reserved",
        "c12a7328-f81f-11d2-ba4b-00a0c93ec93b" => "System",
        "de94bba4-06d1-4d40-a16a-bfd50179d6ac" => "Recovery",
        _ => "Unknown",
    }
}

fn mbr_kind(code: u8) -> &'static str {
    match code {
        0x01 => "FAT12",
        0x04 | 0x06 => "FAT16",
        0x05 => "Extended",
        0x07 => "IFS",
        0x0B => "FAT32",
        0x0C => "FAT32 XINT13",
        0x0E => "XINT13",
        0x0F => "XINT13 Extended",
        0x27 => "Recovery",
        _ => "Unknown",
    }
}

/// A readable name for a GPT partition type, from the published type GUIDs (UEFI
/// specification, Microsoft, freedesktop.org Discoverable Partitions, Apple, BSD).
pub(crate) fn gpt_type_name(type_guid: &str) -> &'static str {
    match type_guid {
        "ebd0a0a2-b9e5-4433-87c0-68b6b72699c7" => "Basic data",
        "e3c9e316-0b5c-4db8-817d-f92df00215ae" => "Microsoft reserved",
        "c12a7328-f81f-11d2-ba4b-00a0c93ec93b" => "EFI system",
        "de94bba4-06d1-4d40-a16a-bfd50179d6ac" => "Windows recovery",
        "5808c8aa-7e8f-42e0-85d2-e1e90434cfb3" => "Dynamic disk metadata (LDM)",
        "af9b60a0-1431-4f62-bc68-3311714a69ad" => "Dynamic disk data (LDM)",
        "e75caf8f-f680-4cee-afa3-b001e56efc2d" => "Storage Spaces member",
        "558d43c5-a1ac-43c0-aac8-d1472b2923d1" => "Storage Replica",
        "37affc90-ef7d-4e96-91c3-2d7ae055b174" => "IBM GPFS",
        "024dee41-33e7-11d3-9d69-0008c781f39f" => "MBR partition scheme",
        "21686148-6449-6e6f-744e-656564454649" => "BIOS boot",
        "d3bfe2de-3daf-11df-ba40-e3a556d89593" => "Intel Fast Flash (iFFS)",
        "0fc63daf-8483-4772-8e79-3d69d8477de4" => "Linux file system",
        "0657fd6d-a4ab-43c4-84e5-0933c84b4f4f" => "Linux swap",
        "e6d6d379-f507-44c2-a23c-238f2a3df928" => "Linux LVM",
        "a19d880f-05fc-4d3b-a006-743f0f84911e" => "Linux RAID",
        "933ac7e1-2eb4-4f13-b844-0e14e2aef915" => "Linux /home",
        "3b8f8425-20e0-4f3b-907f-1a25a76f98e8" => "Linux /srv",
        "4f68bce3-e8cd-4db1-96e7-fbcaf984b709" => "Linux root (x86-64)",
        "44479540-f297-41b2-9af7-d131d5f0458a" => "Linux root (x86)",
        "b921b045-1df0-41c3-af44-4c6f280d3fae" => "Linux root (ARM64)",
        "69dad710-2ce4-4e3c-b16c-21a1d49abed3" => "Linux root (ARM)",
        "bc13c2ff-59e6-4262-a352-b275fd6f7172" => "Linux extended boot",
        "ca7d7ccb-63ed-4c53-861c-1742536059cc" => "Linux LUKS",
        "8da63339-0007-60c0-c436-083ac8230908" => "Linux reserved",
        "7c3457ef-0000-11aa-aa11-00306543ecac" => "Apple APFS",
        "48465300-0000-11aa-aa11-00306543ecac" => "Apple HFS+",
        "426f6f74-0000-11aa-aa11-00306543ecac" => "Apple boot",
        "53746f72-6167-11aa-aa11-00306543ecac" => "Apple Core Storage",
        "52414944-0000-11aa-aa11-00306543ecac" => "Apple RAID",
        "6a898cc3-1dd2-11b2-99a6-080020736631" => "ZFS (Solaris, Apple)",
        "516e7cb6-6ecf-11d6-8ff8-00022d09712b" => "FreeBSD UFS",
        "516e7cb5-6ecf-11d6-8ff8-00022d09712b" => "FreeBSD swap",
        "516e7cba-6ecf-11d6-8ff8-00022d09712b" => "FreeBSD ZFS",
        "83bd6b9d-7f41-11dc-be0b-001560b84f0f" => "FreeBSD boot",
        "824cc7a0-36a8-11e3-890a-952519ad3f61" => "OpenBSD",
        "49f48d5a-b10e-11dc-b99b-0019d1879648" => "NetBSD FFS",
        "fe3a2a5d-4f32-41a7-b725-accc3285a309" => "ChromeOS kernel",
        "3cb8e202-3b7e-47dd-8a3c-7ff2a13cfcec" => "ChromeOS root",
        "aa31e02a-400f-11db-9590-000c2911d1b8" => "VMware VMFS",
        "9d275380-40ad-11db-bf97-000c2911d1b8" => "VMware reserved",
        "bfbfafe7-a34f-448a-9a5b-6213eb736c22" => "Lenovo boot",
        "f4019732-066e-4e12-8273-346c5641494f" => "Sony boot",
        "00000000-0000-0000-0000-000000000000" => "Unused",
        _ => "Unknown type",
    }
}

/// A readable name for an MBR partition type code, from the widely published list.
pub(crate) fn mbr_type_name(code: u8) -> &'static str {
    match code {
        0x01 => "FAT12",
        0x04 => "FAT16 (under 32 MB)",
        0x05 => "Extended",
        0x06 => "FAT16",
        0x07 => "NTFS, exFAT or ReFS",
        0x0B => "FAT32",
        0x0C => "FAT32 (LBA)",
        0x0E => "FAT16 (LBA)",
        0x0F => "Extended (LBA)",
        0x11 => "Hidden FAT12",
        0x12 => "OEM diagnostics or recovery",
        0x14 | 0x16 => "Hidden FAT16",
        0x17 => "Hidden NTFS or exFAT",
        0x1B | 0x1C => "Hidden FAT32",
        0x1E => "Hidden FAT16 (LBA)",
        0x27 => "Windows recovery",
        0x42 => "Dynamic disk (LDM)",
        0x82 => "Linux swap",
        0x83 => "Linux",
        0x84 => "Hibernation (Intel Rapid Start)",
        0x85 => "Linux extended",
        0x8E => "Linux LVM",
        0xA5 => "FreeBSD",
        0xA6 => "OpenBSD",
        0xA8 => "Apple UFS",
        0xA9 => "NetBSD",
        0xAB => "Apple boot",
        0xAF => "Apple HFS or HFS+",
        0xBF => "Solaris",
        0xDE => "Dell utility",
        0xEE => "GPT protective",
        0xEF => "EFI system",
        0xFB => "VMware VMFS",
        0xFC => "VMware swap",
        0xFD => "Linux RAID",
        _ => "Unknown type",
    }
}

/// Disks whose partitions are managed by something other than the partition table: the
/// table alone does not describe their volumes, so changing it here would damage them.
/// Returns why, or "".
pub(crate) fn managed_by(names: &[&str]) -> &'static str {
    if names.iter().any(|n| n.contains("(LDM)")) {
        return "This is a dynamic disk: its volumes are described by Windows' Logical Disk Manager database, not by the partition table, so it is only read here. Change it in Disk Management.";
    }
    if names.contains(&"Storage Spaces member") {
        return "This disk belongs to a Storage Spaces pool, which manages its space, so it is only read here. Change the pool in Settings, Storage Spaces; the pool's own virtual disk can be partitioned instead.";
    }
    ""
}

#[derive(Debug, Clone, PartialEq)]
struct Part {
    number: u32,
    offset: u64,
    size: u64,
    kind: &'static str,
    /// A readable name for the partition type.
    name: &'static str,
    /// The MBR active flag.
    active: bool,
}

/// What a disk's driver reports.
#[derive(Debug, Default, Clone, PartialEq)]
struct Facts {
    /// Windows confirmed the disk is write-protected (not merely "writability unknown").
    protected: bool,
    /// This device, as long as it stays; None if it cannot be told.
    identity: Option<String>,
    /// Taken from the disk's last answer, because it did not answer in time now.
    slow: bool,
    model: String,
    serial: String,
    firmware: String,
    bus: &'static str,
    media: &'static str,
    size: u64,
    sector: u64,
    readonly: bool,
    style: &'static str,
    /// The disk's GPT GUID or MBR signature in hex, part of the app's own disk id.
    disk_id: String,
    /// The same, as Get-Disk prints it: GPT `{guid}` or the MBR signature in decimal.
    windows_id: String,
    /// Where partitions may go.
    usable: (u64, u64),
    parts: Vec<Part>,
    /// MBR extended containers: no new primary partition may go inside one.
    containers: Vec<(u64, u64)>,
    /// Windows keeps the disk offline: its volumes are not mounted.
    offline: bool,
    /// The partition table query was answered, so `style` and `windows_id` mean something.
    table_read: bool,
}

/// Decodes the driver replies for one disk.
fn decode(descriptor: &[u8], geometry: &[u8], layout: Option<&[u8]>, writable: bool, seek_penalty: Option<bool>) -> Facts {
    let vendor = text_at(descriptor, le32(descriptor, 12));
    let product = text_at(descriptor, le32(descriptor, 16));
    let model = if vendor.is_empty() || product.starts_with(&vendor) {
        product
    } else {
        format!("{vendor} {product}")
    };
    let size = le64(geometry, 24);
    let sector = u64::from(le32(geometry, 20));
    let mut facts = Facts {
        model,
        serial: text_at(descriptor, le32(descriptor, 24)),
        firmware: text_at(descriptor, le32(descriptor, 20)),
        bus: bus_name(le32(descriptor, 28)),
        media: match seek_penalty {
            Some(true) => "HDD",
            Some(false) => "SSD",
            None => "Unspecified",
        },
        size,
        sector,
        readonly: !writable,
        protected: false,
        identity: None,
        style: "RAW",
        usable: (sector, size),
        ..Facts::default()
    };
    let Some(l) = layout else { return facts };
    facts.table_read = true;
    match le32(l, 0) {
        0 => {
            facts.style = "MBR";
            facts.disk_id = format!("{:08X}", le32(l, 8));
            facts.windows_id = le32(l, 8).to_string();
        }
        1 if l.len() >= 48 => {
            facts.style = "GPT";
            facts.disk_id = l[8..24].iter().map(|b| format!("{b:02X}")).collect();
            facts.windows_id = format!("{{{}}}", guid(&l[8..24]));
            let start = le64(l, 24);
            facts.usable = (start, start + le64(l, 32));
        }
        _ => return facts,
    }
    facts.parts = parts(l);
    facts.containers = containers(l);
    facts
}

/// The MBR extended containers in a raw drive layout, as (start, end).
fn containers(l: &[u8]) -> Vec<(u64, u64)> {
    if le32(l, 0) != 0 {
        return Vec::new();
    }
    (0..le32(l, 4) as usize)
        .filter_map(|i| l.get(48 + 144 * i..48 + 144 * (i + 1)))
        .filter(|e| [0x05, 0x0F, 0x85].contains(&e[32]) && le64(e, 16) > 0)
        .map(|e| (le64(e, 8), le64(e, 8) + le64(e, 16)))
        .collect()
}

/// The partitions in a raw drive layout, in disk order.
fn parts(l: &[u8]) -> Vec<Part> {
    let mut found = Vec::new();
    for i in 0..le32(l, 4) as usize {
        let Some(e) = l.get(48 + 144 * i..48 + 144 * (i + 1)) else { break };
        let (number, size) = (le32(e, 24), le64(e, 16));
        // Unused MBR slots and extended containers have no number.
        if number == 0 || size == 0 {
            continue;
        }
        let (kind, name, active) = if le32(e, 0) == 1 {
            let t = guid(&e[32..48]);
            (gpt_kind(&t), gpt_type_name(&t), false)
        } else {
            (mbr_kind(e[32]), mbr_type_name(e[32]), e[33] != 0)
        };
        found.push(Part { number, offset: le64(e, 8), size, kind, name, active });
    }
    found.sort_by_key(|p| p.offset);
    found
}

/// The unallocated space where a partition can go, in disk order, as (offset, size):
/// each gap starts on a 1 MiB boundary and is rounded down to whole MiB. Gaps under
/// 1 MiB, which are only alignment, are left out.
fn free_regions(parts: &[Part], containers: &[(u64, u64)], usable: (u64, u64)) -> Vec<(u64, u64)> {
    let mut used: Vec<(u64, u64)> = parts.iter().map(|p| (p.offset, p.offset + p.size)).chain(containers.iter().copied()).collect();
    used.sort();
    used.push((usable.1, usable.1));
    let mut cursor = usable.0;
    let mut found = Vec::new();
    for (from, to) in used {
        let start = cursor.div_ceil(MIB) * MIB;
        let end = from.min(usable.1);
        if end > start && (end - start) / MIB > 0 {
            found.push((start, (end - start) / MIB * MIB));
        }
        cursor = cursor.max(to);
    }
    found
}

/// The largest free gap, starting on a 1 MiB boundary, rounded down to whole MiB.
#[cfg(test)]
fn largest_free(parts: &[Part], usable: (u64, u64)) -> u64 {
    free_regions(parts, &[], usable).iter().map(|r| r.1).max().unwrap_or(0)
}

#[cfg(windows)]
fn read_disk(number: u32) -> Option<Facts> {
    let disk = sys::query_handle(&format!(r"\\.\PhysicalDrive{number}")).ok()?;
    // StorageDeviceProperty, PropertyStandardQuery.
    let descriptor = sys::ioctl(&disk, IOCTL_STORAGE_QUERY_PROPERTY, &[0u8; 12], 1024).ok()?;
    // No geometry means no media, such as an empty card reader.
    let geometry = sys::ioctl(&disk, IOCTL_DISK_GET_DRIVE_GEOMETRY_EX, &[], 256).ok()?;
    let layout = sys::ioctl(&disk, IOCTL_DISK_GET_DRIVE_LAYOUT_EX, &[], 64 * 1024).ok();
    let asked = sys::ioctl(&disk, IOCTL_DISK_IS_WRITABLE, &[], 0).map(|_| ()).map_err(|e| e.raw_os_error());
    let writable = asked.is_ok();
    // GET_DISK_ATTRIBUTES: Version, Reserved, Attributes; bit 0 is DISK_ATTRIBUTE_OFFLINE.
    let attributes = sys::ioctl(&disk, IOCTL_DISK_GET_DISK_ATTRIBUTES, &[], 16).ok().filter(|a| a.len() >= 16).map(|a| le64(&a, 8));
    let offline = attributes.is_some_and(|a| a & crate::protect::OFFLINE != 0);
    let changes = sys::ioctl(&disk, IOCTL_STORAGE_CHECK_VERIFY2, &[], 4).ok().filter(|c| c.len() >= 4).map(|c| le32(&c, 0));
    // StorageDeviceSeekPenaltyProperty: whether the drive has moving heads.
    let mut query = [0u8; 12];
    query[0] = 7;
    let seek = sys::ioctl(&disk, IOCTL_STORAGE_QUERY_PROPERTY, &query, 12)
        .ok()
        .filter(|r| r.len() > 8)
        .map(|r| r[8] != 0);
    let facts = decode(&descriptor, &geometry, layout.as_deref(), writable, seek);
    let identity = crate::protect::identity(sys::handle_name(&disk).as_deref(), changes, &facts.serial, facts.size);
    // Just after a disk comes online write-protected, the writability query can still say
    // yes. What Windows confirmed counts, so the engine's read-only checks see it too.
    let protected = crate::protect::confirmed_readonly(attributes, asked);
    Some(Facts { offline, protected, readonly: facts.readonly || protected, identity, ..facts })
}

/// Where a volume lives: (disk, starting offset) for each piece of it.
#[cfg(windows)]
fn volume_extents(path: &str) -> Option<Vec<(u32, u64)>> {
    let volume = sys::query_handle(path).ok()?;
    let extents = sys::ioctl(&volume, IOCTL_VOLUME_GET_VOLUME_DISK_EXTENTS, &[], 8 + 24 * 32).ok()?;
    let count = le32(&extents, 0) as usize;
    Some(
        (0..count)
            .map(|i| (le32(&extents, 8 + 24 * i), le64(&extents, 16 + 24 * i)))
            .collect(),
    )
}

struct Volume {
    /// `\\?\Volume{...}\`
    path: String,
    letters: Vec<String>,
    extents: Vec<(u32, u64)>,
}

struct Scan {
    /// None when the disk did not answer in time.
    disks: Vec<(u32, Option<Facts>)>,
    volumes: Vec<Volume>,
    /// The disks holding Windows and its boot partition; None if unknown.
    system: Option<Vec<u32>>,
    /// Letters of the volumes left out because their disk is not safe to mount from.
    hidden: Vec<String>,
}

#[cfg(windows)]
fn scan() -> Scan {
    let numbers = sys::disk_numbers(MAX_DISKS);
    let disk_jobs: Vec<(String, Box<dyn FnOnce() -> Option<Facts> + Send>)> = numbers
        .iter()
        .copied()
        .map(|n| (format!("disk {n}"), Box::new(move || remember(n, read_disk(n))) as Box<dyn FnOnce() -> _ + Send>))
        .collect();
    let names = sys::volume_names();
    let volume_jobs: Vec<(String, Box<dyn FnOnce() -> Extents + Send>)> = names
        .iter()
        .map(|(path, _)| {
            let device = path.trim_end_matches('\\').to_string();
            (format!("extents {path}"), Box::new(move || volume_extents(&device)) as Box<dyn FnOnce() -> _ + Send>)
        })
        .collect();
    let boot = sys::system_partition().map(|p| format!(r"\\?\GLOBALROOT{p}"));
    type Extents = Option<Vec<(u32, u64)>>;
    let boot_job: Vec<(String, Box<dyn FnOnce() -> Extents + Send>)> = vec![(
        "boot volume".to_string(),
        Box::new(move || boot.and_then(|b| volume_extents(&b))) as Box<dyn FnOnce() -> _ + Send>,
    )];
    // All three groups run at the same time.
    let (disks, (extents, boot)) = std::thread::scope(|s| {
        let v = s.spawn(|| all_with_limit(volume_jobs));
        let b = s.spawn(|| all_with_limit(boot_job));
        let d = all_with_limit(disk_jobs);
        (d, (v.join().unwrap_or_default(), b.join().unwrap_or_default()))
    });

    let volumes: Vec<Volume> = names
        .into_iter()
        .zip(extents)
        .map(|((path, letters), extents)| Volume { path, letters, extents: extents.flatten().unwrap_or_default() })
        .collect();
    let windows = std::env::var("SystemDrive").unwrap_or_else(|_| "C:".into()).to_uppercase();
    let boot: Vec<(u32, u64)> = boot.into_iter().next().flatten().flatten().unwrap_or_default();
    let disks: Vec<(u32, Option<Facts>)> = numbers
        .into_iter()
        .zip(disks)
        // Some(None) is a disk that does not exist or has no media: left out.
        .filter_map(|(n, d)| match d {
            // Out of time: the disk's last answer, if recent, marked slow.
            None => Some((n, recalled(n))),
            Some(None) => None,
            Some(Some(facts)) => Some((n, Some(facts))),
        })
        .collect();
    // Before anything reads a file from a volume (which mounts it): in the recovery
    // environment, only volumes of write-protected or allowed disks are kept.
    let (mut volumes, mut hidden) = (volumes, Vec::new());
    if crate::environment::is_winpe() {
        let flags: Vec<(u32, bool)> = disks.iter().map(|(n, f)| (*n, f.as_ref().is_none_or(unprotected))).collect();
        let closed = crate::protect::closed_set(&flags, volumes.iter().flat_map(|v| v.extents.iter().map(|e| e.0)));
        volumes.retain(|v| {
            let on: Vec<u32> = v.extents.iter().map(|e| e.0).collect();
            let name = sys::wide(&v.path);
            // SAFETY: a NUL-terminated volume name; the drive type is read without mounting.
            let optical = unsafe { sys::GetDriveTypeW(name.as_ptr()) } == 5;
            let keep = crate::protect::may_open(&on, &closed, optical);
            if !keep {
                hidden.extend(v.letters.iter().cloned());
            }
            keep
        });
    }
    let system = if crate::environment::is_winpe() {
        // WinPE runs from a RAM disk (X:) that is on no disk, and no installed Windows is
        // running: only the disks the recovery media boots from are protected, so the
        // offline Windows disk can be backed up, cloned or restored.
        let mut disks: Vec<u32> = boot.iter().map(|e| e.0).collect();
        for v in volumes.iter().filter(|v| crate::environment::is_recovery_media(&v.path)) {
            disks.extend(v.extents.iter().map(|e| e.0));
        }
        Some(disks)
    } else {
        volumes.iter().find(|v| v.letters.contains(&windows)).filter(|v| !v.extents.is_empty()).map(|v| {
            let mut disks: Vec<u32> = v.extents.iter().map(|e| e.0).collect();
            disks.extend(boot.iter().map(|e| e.0));
            disks
        })
    };
    Scan { disks, volumes, system, hidden }
}

#[cfg(not(windows))]
fn scan() -> Scan {
    Scan { disks: Vec::new(), volumes: Vec::new(), system: None, hidden: Vec::new() }
}

impl Scan {
    /// If Windows' disks could not be found, every disk counts as one, so nothing
    /// can be overwritten by mistake.
    fn is_system(&self, disk: u32) -> bool {
        self.system.as_ref().is_none_or(|d| d.contains(&disk))
    }
    fn letters(&self, disk: u32) -> Vec<&String> {
        self.volumes
            .iter()
            .filter(|v| v.extents.iter().any(|e| e.0 == disk))
            .flat_map(|v| &v.letters)
            .collect()
    }
    fn volume_at(&self, disk: u32, offset: u64) -> Option<&Volume> {
        self.volumes.iter().find(|v| v.extents.contains(&(disk, offset)))
    }
}

/// How a disk is connected (USB, SD, NVMe…), as Get-PhysicalDisk names it, or None if it
/// does not answer.
pub fn bus_of(number: u32) -> Option<&'static str> {
    #[cfg(windows)]
    let now = with_limit(format!("bus {number}"), move || read_disk(number)).flatten();
    #[cfg(not(windows))]
    let now: Option<Facts> = None;
    now.or_else(|| recalled(number)).map(|f| f.bus)
}

/// Says what went wrong with a disk, in plain words when the drive has dropped off,
/// which a USB drive does when it resets.
pub(crate) fn disk_error(what: &str, e: &std::io::Error) -> String {
    match e.raw_os_error() {
        Some(2 | 3 | 21 | 433 | 1117 | 1167) => format!(
            "{what}: the drive disconnected or stopped answering (it reset). Wait until it shows again, then retry."
        ),
        _ => format!("{what}: {e}."),
    }
}

/// The last answer from each disk, kept even when it arrives after the time limit,
/// so a drive that stalls now and then can still be listed.
static ANSWERS: Mutex<Option<HashMap<u32, (std::time::Instant, Facts)>>> = Mutex::new(None);

fn remember(disk: u32, facts: Option<Facts>) -> Option<Facts> {
    let mut answers = ANSWERS.lock().unwrap_or_else(|p| p.into_inner());
    let answers = answers.get_or_insert_with(HashMap::new);
    match &facts {
        Some(f) => answers.insert(disk, (std::time::Instant::now(), f.clone())),
        None => answers.remove(&disk),
    };
    facts
}

/// Records a disk's partition table as this app has just written it, so a disk that
/// answers slowly is not shown with partitions it no longer has.
pub(crate) fn note_layout(disk: u32, layout: &[u8]) {
    let mut answers = ANSWERS.lock().unwrap_or_else(|p| p.into_inner());
    if let Some((when, facts)) = answers.as_mut().and_then(|a| a.get_mut(&disk)) {
        facts.parts = parts(layout);
        *when = std::time::Instant::now();
    }
}

/// Drops a disk's saved answer after a change this app could not read back, so the
/// disk shows as not responding until it answers, rather than as it was.
pub(crate) fn forget(disk: u32) {
    let mut answers = ANSWERS.lock().unwrap_or_else(|p| p.into_inner());
    if let Some(a) = answers.as_mut() {
        a.remove(&disk);
    }
}

fn recalled(disk: u32) -> Option<Facts> {
    let answers = ANSWERS.lock().unwrap_or_else(|p| p.into_inner());
    let (when, facts) = answers.as_ref()?.get(&disk)?;
    (when.elapsed() < REMEMBER).then(|| Facts { slow: true, ..facts.clone() })
}

fn app_id(facts: &Facts) -> String {
    format!("{}|{}|{}", facts.serial, facts.size, facts.disk_id)
}

/// What a drive behind a USB adapter says it is. Windows names only the adapter there, so
/// every screen asks for the name through `shown_model` and gets the drive's own once known.
static OWN_NAMES: Mutex<Option<HashMap<u32, String>>> = Mutex::new(None);

/// Remembers the drive's own name for a disk number; an empty name forgets it.
pub fn set_own_name(number: u32, model: &str) {
    if let Ok(mut names) = OWN_NAMES.lock() {
        let names = names.get_or_insert_with(HashMap::new);
        if model.trim().is_empty() {
            names.remove(&number);
        } else {
            names.insert(number, model.trim().to_string());
        }
    }
}

/// Disks that are gone take their names with them: the number may be reused by another drive.
pub fn keep_own_names(present: impl Fn(u32) -> bool) {
    for list in [&OWN_NAMES, &NICKNAMES] {
        if let Ok(mut names) = list.lock() {
            if let Some(names) = names.as_mut() {
                names.retain(|n, _| present(*n));
            }
        }
    }
}

/// Names the user gave drives in Settings. They win over the drive's own name on every screen.
static NICKNAMES: Mutex<Option<HashMap<u32, String>>> = Mutex::new(None);

/// Sets or, with an empty name, clears the user's name for a disk number.
pub fn set_nickname(number: u32, name: &str) {
    if let Ok(mut names) = NICKNAMES.lock() {
        let names = names.get_or_insert_with(HashMap::new);
        let name = name.trim();
        if name.is_empty() {
            names.remove(&number);
        } else {
            names.insert(number, name.chars().take(80).collect());
        }
    }
}

fn shown_model(number: u32, windows_name: &str) -> String {
    let nickname = NICKNAMES.lock().ok().and_then(|names| names.as_ref()?.get(&number).cloned());
    nickname
        .or_else(|| OWN_NAMES.lock().ok().and_then(|names| names.as_ref()?.get(&number).cloned()))
        .unwrap_or_else(|| windows_name.to_string())
}

/// Lists the disks for the Clone tab.
/// Not confirmed write-protected, and writing was never allowed to this very device: in
/// the recovery environment such a disk must not be mounted from. A disk that did not
/// answer this time is judged on old facts, so it counts too.
fn unprotected(f: &Facts) -> bool {
    f.slow || (!f.protected && !f.offline && !f.identity.as_ref().is_some_and(|id| crate::protect::allowed().contains(id)))
}

/// Whether a disk is shown as read-only. An unprotected disk in the recovery environment
/// is, so that nothing offers to write to it.
fn shown_readonly(f: &Facts) -> bool {
    f.readonly || crate::protect::needs_allowance(crate::environment::is_winpe(), f.slow, f.protected, allowed(f))
}

fn allowed(f: &Facts) -> bool {
    f.identity.as_ref().is_some_and(|id| crate::protect::allowed().contains(id))
}

/// Test-only: after the swap, clears the read-only attribute Windows gave the disk that
/// arrived, to stand for media that arrives writable. The disk stays offline.
#[cfg(all(test, windows))]
pub(crate) fn test_unprotect_arrival() {
    let Some(number) = std::env::var("GATE_UNPROTECT").ok().and_then(|s| s.parse::<u32>().ok()) else { return };
    let cleared = attribute_handle(number.into()).and_then(|d| set_attribute(&d, DISK_ATTRIBUTE_READ_ONLY, false));
    println!("test: cleared read-only on disk {number}: {cleared:?}");
}

/// For the replacement tests: waits before a handle that writes is opened, after the
/// operation has already looked at the disk, so the disk can be swapped in between.
#[cfg(all(test, windows))]
pub(crate) fn test_pause() {
    if let Some(seconds) = std::env::var("GATE_PAUSE").ok().and_then(|s| s.parse().ok()) {
        println!("pausing {seconds} s before opening the disk for writing");
        std::thread::sleep(std::time::Duration::from_secs(seconds));
        test_unprotect_arrival();
    }
}

#[cfg(windows)]
const BUS_FILE_BACKED_VIRTUAL: u32 = 15;

/// The allowance identity of the disk a handle is open on, asked entirely of that handle.
#[cfg(windows)]
fn handle_identity(disk: &File) -> Option<String> {
    let changes = sys::ioctl(disk, IOCTL_STORAGE_CHECK_VERIFY2, &[], 4).ok().filter(|c| c.len() >= 4).map(|c| le32(&c, 0));
    let descriptor = sys::ioctl(disk, IOCTL_STORAGE_QUERY_PROPERTY, &[0u8; 12], 1024).ok()?;
    let geometry = sys::ioctl(disk, IOCTL_DISK_GET_DRIVE_GEOMETRY_EX, &[], 256).ok()?;
    let serial = text_at(&descriptor, le32(&descriptor, 24));
    crate::protect::identity(sys::handle_name(disk).as_deref(), changes, &serial, le64(&geometry, 24))
}

/// The backend's write gate. In the recovery environment the person must have allowed
/// writing to the very device `disk` is open on. A handle stays on its device: if that
/// disk is pulled, writing fails; it never reaches whatever took the number. Whether the
/// disk is offline or read-only plays no part: an offline disk accepts raw writes.
#[cfg(windows)]
pub(crate) fn authorize(disk: &File, number: u32) -> Result<(), String> {
    let id = if crate::environment::is_winpe() { handle_identity(disk) } else { None };
    if crate::protect::may_write(crate::environment::is_winpe(), id.as_deref(), &crate::protect::allowed()) {
        if crate::environment::is_winpe() {
            note_media(disk);
        }
        Ok(())
    } else {
        Err(format!("Disk {number} is write-protected. Allow writing to it first (Disks page), then try again."))
    }
}

/// Opens a disk only to ask whether it may be written, for an early and clear refusal.
/// Every handle that writes is authorized again where it is opened.
#[cfg(windows)]
pub(crate) fn write_allowed(number: u32) -> Result<(), String> {
    if !crate::environment::is_winpe() {
        return Ok(());
    }
    let disk = attribute_handle(number.into()).map_err(|e| format!("Disk {number} did not answer, so it is not written: {e}"))?;
    authorize(&disk, number)
}

/// The same gate for what writes through a volume: every disk the volume says it is on.
#[cfg(windows)]
pub(crate) fn authorize_volume(volume: &File) -> Result<(), String> {
    if !crate::environment::is_winpe() {
        return Ok(());
    }
    let extents = sys::ioctl(volume, IOCTL_VOLUME_GET_VOLUME_DISK_EXTENTS, &[], 8 + 24 * 32)
        .map_err(|e| format!("Windows would not say which disk this volume is on, so it is not written: {e}"))?;
    let count = le32(&extents, 0) as usize;
    if count == 0 {
        return Err("This volume is on no disk, so it is not written.".into());
    }
    (0..count).try_for_each(|i| write_allowed(le32(&extents, 8 + 24 * i)))
}

/// Before a tool that takes only a name (a drive letter, a volume path, a folder) writes.
/// The check is made through a handle on the volume there now; the tool then opens the
/// name itself, so this cannot bind the tool to that device. A replacement disk that
/// arrives in between is offline, with no volume or letter, until it is mounted read-only.
#[cfg(windows)]
pub(crate) fn authorize_path(path: &str) -> Result<(), String> {
    #[cfg(test)]
    test_pause();
    if !crate::environment::is_winpe() {
        return Ok(());
    }
    let root = sys::volume_root(path).ok_or(format!("Windows would not say which volume {path} is on, so it is not written."))?;
    // A network share is no local disk.
    if root.starts_with(r"\\") && !root.starts_with(r"\\?\") {
        return Ok(());
    }
    let root = root.trim_end_matches('\\');
    let device = if root.len() == 2 { format!(r"\\.\{root}") } else { root.to_string() };
    let volume = sys::query_handle(&device).map_err(|e| format!("Could not open {root} to check it: {e}"))?;
    authorize_volume(&volume)
}

/// What each handle authorized for writing was authorized on. A memory card swapped
/// inside one reader keeps the device, and so an open handle; only the media count
/// changes. Filled in the recovery environment only.
#[cfg(windows)]
static MEDIA: std::sync::Mutex<crate::protect::Records> = std::sync::Mutex::new(crate::protect::Records::new());

#[cfg(windows)]
fn media() -> std::sync::MutexGuard<'static, crate::protect::Records> {
    MEDIA.lock().unwrap_or_else(|p| p.into_inner())
}

#[cfg(windows)]
fn handle_key(disk: &File) -> usize {
    use std::os::windows::io::AsRawHandle;
    disk.as_raw_handle() as usize
}

#[cfg(windows)]
fn media_count(disk: &File) -> Option<u32> {
    sys::ioctl(disk, IOCTL_STORAGE_CHECK_VERIFY2, &[], 4).ok().filter(|c| c.len() >= 4).map(|c| le32(&c, 0))
}

#[cfg(windows)]
fn note_media(disk: &File) {
    let count = media_count(disk);
    // For the media-change tests: records another count than the device reports.
    #[cfg(test)]
    let count = if std::env::var("GATE_MEDIA_CHANGE").is_ok() { count.map(|c| c.wrapping_add(1)) } else { count };
    media().note(handle_key(disk), sys::handle_name(disk).as_deref(), count);
}

/// Called before writing through an authorized handle. In the recovery environment it
/// fails unless this handle was authorized for the medium now in the drive. A swap between
/// this check and the write it guards is not caught, and whether Windows counts a swap it
/// was not asked about is untested.
#[cfg(windows)]
pub(crate) fn same_media(disk: &File) -> std::io::Result<()> {
    if !crate::environment::is_winpe() {
        return Ok(());
    }
    let (name, count) = (sys::handle_name(disk), media_count(disk));
    if media().unchanged(handle_key(disk), name.as_deref(), count) {
        Ok(())
    } else {
        Err(std::io::Error::other("the medium in the drive changed, so nothing more is written to it"))
    }
}

/// A second handle to the same open disk, authorized for exactly what the first one was.
#[cfg(windows)]
pub(crate) fn duplicate(disk: &File) -> std::io::Result<File> {
    let copy = disk.try_clone()?;
    media().copy(handle_key(disk), handle_key(&copy));
    Ok(copy)
}

/// Re-checks, while a long write to a file runs, that its destination is still on a disk
/// that was allowed. The file was opened by name, so a disk replaced after the first check
/// would otherwise be noticed only by Windows' own enforcement.
pub(crate) struct DestinationWatch {
    path: String,
    every: std::time::Duration,
    last: std::time::Instant,
    check: fn(&str) -> Result<(), String>,
}

impl DestinationWatch {
    pub(crate) fn new(path: &str) -> Self {
        Self::with(path, std::time::Duration::from_secs(5), authorize_path)
    }

    pub(crate) fn with(path: &str, every: std::time::Duration, check: fn(&str) -> Result<(), String>) -> Self {
        Self { path: path.to_string(), every, last: std::time::Instant::now(), check }
    }

    /// Cheap between intervals; at each one asks again and fails if the answer is no.
    pub(crate) fn check(&mut self) -> std::io::Result<()> {
        if self.last.elapsed() < self.every {
            return Ok(());
        }
        self.last = std::time::Instant::now();
        (self.check)(&self.path).map_err(std::io::Error::other)
    }
}

/// A writer that checks its destination before the writes that come at each interval.
pub(crate) struct Watched<W> {
    pub inner: W,
    pub watch: DestinationWatch,
}

impl<W: std::io::Write> std::io::Write for Watched<W> {
    fn write(&mut self, buffer: &[u8]) -> std::io::Result<usize> {
        self.watch.check()?;
        self.inner.write(buffer)
    }
    fn flush(&mut self) -> std::io::Result<()> {
        self.inner.flush()
    }
}
impl<W> std::ops::Deref for Watched<W> {
    type Target = W;
    fn deref(&self) -> &W {
        &self.inner
    }
}
impl<W> std::ops::DerefMut for Watched<W> {
    fn deref_mut(&mut self) -> &mut W {
        &mut self.inner
    }
}

/// An authorized handle for writers that only need `Write`: every write is checked, not
/// just the start of the step.
pub(crate) struct Checked<'a>(pub &'a File);

impl std::io::Read for Checked<'_> {
    fn read(&mut self, buffer: &mut [u8]) -> std::io::Result<usize> {
        std::io::Read::read(&mut self.0, buffer)
    }
}
impl std::io::Write for Checked<'_> {
    fn write(&mut self, buffer: &[u8]) -> std::io::Result<usize> {
        same_media(self.0)?;
        std::io::Write::write(&mut self.0, buffer)
    }
    fn flush(&mut self) -> std::io::Result<()> {
        std::io::Write::flush(&mut self.0)
    }
}
impl std::io::Seek for Checked<'_> {
    fn seek(&mut self, to: std::io::SeekFrom) -> std::io::Result<u64> {
        std::io::Seek::seek(&mut self.0, to)
    }
}

/// The one rule for the tests that erase a disk: a small Windows virtual disk that is not
/// the system disk. A virtual disk of that size holding real data would still pass.
#[cfg(test)]
pub(crate) fn disposable(model: &str, size: u64, system: bool) -> Result<(), String> {
    if model.trim() != "Msft Virtual Disk" {
        return Err(format!("\"{}\" is not a Windows virtual disk", model.trim()));
    }
    if size == 0 || size > 16 << 30 {
        return Err(format!("{} GB is not a small test disk (16 GB at most)", size >> 30));
    }
    if system {
        return Err("it is the system disk".into());
    }
    Ok(())
}

/// The disk's own model as Windows reported it, from a layout entry. Never the name shown on
/// screens, which a person may have changed: those are in "model". Empty if the entry has none,
/// so a decision that depends on it fails closed.
pub(crate) fn windows_model(disk: &Value) -> &str {
    disk["windows_model"].as_str().unwrap_or("")
}

/// Panics, before anything is written, unless disk `number` may be erased by a test.
#[cfg(all(test, windows))]
pub(crate) fn require_disposable(number: u64) {
    let layout = layout();
    let disk = layout.as_array().and_then(|a| a.iter().find(|d| d["number"].as_u64() == Some(number)))
        .unwrap_or_else(|| panic!("refusing: there is no disk {number}"));
    if let Err(why) = disposable_entry(disk) {
        panic!("refusing to erase disk {number}: {why}");
    }
}

/// `disposable` for one layout entry: its Windows model, never the name shown on screens.
#[cfg(test)]
pub(crate) fn disposable_entry(disk: &Value) -> Result<(), String> {
    disposable(windows_model(disk), disk["size"].as_u64().unwrap_or(0), disk["system"].as_bool().unwrap_or(true))
}

/// The disk number in `variable`, checked.
#[cfg(all(test, windows))]
pub(crate) fn test_disk<T: std::str::FromStr + Copy + Into<u64>>(variable: &str) -> T {
    let number: T = std::env::var(variable).ok().and_then(|v| v.parse().ok()).unwrap_or_else(|| panic!("set {variable} to a disk number"));
    require_disposable(number.into());
    number
}

/// The same for a test given a volume: every disk the volume is on must be disposable.
#[cfg(all(test, windows))]
pub(crate) fn require_disposable_volume(volume: &str) {
    let handle = sys::query_handle(volume.trim_end_matches('\\')).unwrap_or_else(|e| panic!("refusing: {volume} cannot be identified: {e}"));
    let extents = sys::ioctl(&handle, IOCTL_VOLUME_GET_VOLUME_DISK_EXTENTS, &[], 8 + 24 * 32).unwrap_or_else(|e| panic!("refusing: Windows would not say which disk {volume} is on: {e}"));
    let count = le32(&extents, 0) as usize;
    assert!(count > 0, "refusing: {volume} is on no disk");
    for i in 0..count {
        require_disposable(le32(&extents, 8 + 24 * i).into());
    }
}

/// Makes a virtual disk the app has just attached for its own scratch work writable: in
/// the recovery environment every disk arrives offline and read-only. Anything that is
/// not a virtual disk is refused.
#[cfg(windows)]
pub(crate) fn take_own_disk(number: u32) -> Result<(), String> {
    if !crate::environment::is_winpe() {
        return Ok(());
    }
    let fail = |e: std::io::Error| format!("The temporary virtual disk could not be made writable: {e}");
    let disk = attribute_handle(number.into()).map_err(fail)?;
    if sys::ioctl(&disk, IOCTL_STORAGE_QUERY_PROPERTY, &[0u8; 12], 1024).ok().map(|d| le32(&d, 28)) != Some(BUS_FILE_BACKED_VIRTUAL) {
        return Err(format!("Disk {number} is not a virtual disk."));
    }
    let id = handle_identity(&disk).ok_or("The temporary virtual disk cannot be identified.")?;
    crate::protect::allow(&id).map_err(|e| format!("Could not record the temporary virtual disk: {e}"))?;
    set_attribute(&disk, DISK_ATTRIBUTE_READ_ONLY, false).map_err(fail)?;
    set_attribute(&disk, DISK_ATTRIBUTE_OFFLINE, false).map_err(fail)?;
    let state = sys::ioctl(&disk, IOCTL_DISK_GET_DISK_ATTRIBUTES, &[], 16).map_err(fail)?;
    if state.len() < 16 || le64(&state, 8) & (DISK_ATTRIBUTE_OFFLINE | DISK_ATTRIBUTE_READ_ONLY) != 0 {
        return Err("Windows kept the temporary virtual disk offline or read-only.".into());
    }
    Ok(())
}

/// Only Windows has the recovery environment.
#[cfg(not(windows))]
pub(crate) fn authorize(_: &File, _: u32) -> Result<(), String> {
    Ok(())
}
#[cfg(not(windows))]
pub(crate) fn write_allowed(_: u32) -> Result<(), String> {
    Ok(())
}
#[cfg(not(windows))]
pub(crate) fn authorize_volume(_: &File) -> Result<(), String> {
    Ok(())
}
#[cfg(not(windows))]
pub(crate) fn authorize_path(_: &str) -> Result<(), String> {
    Ok(())
}
#[cfg(not(windows))]
pub(crate) fn take_own_disk(_: u32) -> Result<(), String> {
    Ok(())
}
#[cfg(not(windows))]
pub(crate) fn same_media(_: &std::fs::File) -> std::io::Result<()> {
    Ok(())
}
#[cfg(not(windows))]
pub(crate) fn duplicate(disk: &std::fs::File) -> std::io::Result<std::fs::File> {
    disk.try_clone()
}

pub fn list() -> Value {
    let scan = scan();
    let list = scan.disks.iter().map(|(number, facts)| match facts {
        None => json!({"number": number, "responding": false, "model": "", "id": "",
            "size": 0, "sector": 0, "system": true, "readonly": true, "letters": []}),
        Some(f) => json!({
            "number": number, "responding": true, "id": app_id(f), "model": shown_model(*number, &f.model),
            "serial": f.serial, "bus": f.bus, "size": f.size, "sector": f.sector,
            "style": f.style, "system": scan.is_system(*number), "readonly": shown_readonly(f),
            "letters": scan.letters(*number), "slow": f.slow,
        }),
    });
    Value::Array(list.collect())
}

#[tauri::command(async)]
pub fn fast_disks() -> Value {
    list()
}

/// Label, file system, size and free space for each volume root, read in parallel.
/// A volume that does not answer in time gets None.
pub fn volumes(roots: &[String]) -> Vec<Option<(String, String, u64, u64)>> {
    #[cfg(windows)]
    {
        let jobs = roots
            .iter()
            .map(|root| {
                let root = root.clone();
                (format!("volume {root}"), Box::new(move || sys::volume(&root)) as Box<dyn FnOnce() -> _ + Send>)
            })
            .collect();
        all_with_limit(jobs).into_iter().map(Option::flatten).collect()
    }
    #[cfg(not(windows))]
    roots.iter().map(|_| None).collect()
}

/// The Partitions tab's layout, in the shape `partition::plan` checks.
pub fn layout() -> Value {
    let scan = scan();
    let roots: Vec<String> = scan.volumes.iter().map(|v| v.path.clone()).collect();
    let infos = volumes(&roots);
    let info = |path: &str| roots.iter().position(|r| r == path).and_then(|i| infos[i].clone());
    let windows = std::env::var("SystemDrive").unwrap_or_else(|_| "C:".into()).to_uppercase();

    let list = scan.disks.iter().map(|(number, facts)| {
        let Some(f) = facts else {
            return json!({"number": number, "id": "", "model": "Not responding", "windows_model": "", "size": 0, "style": "",
                "sector": 0, "system": false, "readonly": true, "responding": false,
                "largest_free": 0, "free": [], "partitions": []});
        };
        let system = scan.is_system(*number);
        let parts: Vec<Value> = f
            .parts
            .iter()
            .map(|p| {
                let volume = scan.volume_at(*number, p.offset);
                let letter = volume.and_then(|v| v.letters.first()).map(|l| l[..1].to_string());
                let (label, fs, free) = match volume.and_then(|v| info(&v.path)) {
                    Some((label, fs, _, free)) => (label, fs, json!(free)),
                    None => (String::new(), String::new(), Value::Null),
                };
                let holds_windows = volume.is_some_and(|v| v.letters.contains(&windows));
                // What Windows does not read (ext4, APFS, LUKS, swap…) is named from its signatures.
                let detected = if fs.is_empty() { foreign_at(*number, p.offset, p.size) } else { String::new() };
                json!({
                    "number": p.number, "offset": p.offset, "size": p.size, "type": p.kind, "type_name": p.name,
                    "letter": letter.unwrap_or_default(), "volume": volume.map(|v| v.path.as_str()).unwrap_or(""),
                    "label": label, "fs": fs, "free": free, "detected": detected,
                    // Windows runs from it: it can be resized and relabelled, never formatted or deleted.
                    "windows": holds_windows,
                    // Boot files are locked only on the disk Windows uses; elsewhere they are
                    // protected partitions, which need a stronger confirmation.
                    "locked": holds_windows || (system && (p.kind == "System" || p.active)),
                })
            })
            .collect();
        // Regions under 8 MiB, the smallest partition offered, are only alignment slack.
        let free: Vec<(u64, u64)> = if f.style == "RAW" { Vec::new() } else { free_regions(&f.parts, &f.containers, f.usable) }
            .into_iter().filter(|r| r.1 >= 8 * MIB).collect();
        json!({
            "number": number, "id": app_id(f), "windows_id": f.windows_id, "model": shown_model(*number, &f.model),
            "size": f.size, "style": f.style, "sector": f.sector, "system": system,
            "readonly": shown_readonly(f), "responding": true, "slow": f.slow,
            "unprotected": crate::environment::is_winpe() && unprotected(f),
            // What the disk calls itself, as Windows read it. "model" is what screens show and may
            // be a name a person gave the drive; anything that decides what may be written, or
            // records what a disk was, reads this field and never "model".
            "windows_model": f.model,
            // What an allowance to write is given to; empty if the device cannot be told.
            "instance": f.identity.clone().unwrap_or_default(),
            "largest_free": free.iter().map(|r| r.1).max().unwrap_or(0),
            "free": free.iter().map(|(offset, size)| json!({"offset": offset, "size": size})).collect::<Vec<_>>(),
            // Windows keeps a disk offline when another disk has the same ID, as an exact
            // copy does: nothing created on it gets a volume until it has an ID of its own.
            "offline": f.offline,
            "duplicate_of": duplicate_of(&scan, *number, f),
            // A dynamic disk or a Storage Spaces member is described elsewhere than its table:
            // its partitions are shown, never changed.
            "managed": managed_by(&f.parts.iter().map(|p| p.name).collect::<Vec<_>>()),
            "partitions": parts,
        })
    });
    Value::Array(list.collect())
}

/// Another connected disk with the same disk ID (GPT GUID or MBR signature), if any.
fn duplicate_of(scan: &Scan, number: u32, f: &Facts) -> Option<u32> {
    if f.windows_id.is_empty() || f.windows_id == "0" {
        return None;
    }
    scan.disks.iter().find_map(|(n, other)| {
        other.as_ref().filter(|o| *n != number && o.style == f.style && o.windows_id.eq_ignore_ascii_case(&f.windows_id)).map(|_| *n)
    })
}

/// The name the disk gives itself, or None if it does not answer.
pub fn model_of(number: u32) -> Option<String> {
    #[cfg(windows)]
    let now = with_limit(format!("model {number}"), move || read_disk(number)).flatten();
    #[cfg(not(windows))]
    let now: Option<Facts> = None;
    now.or_else(|| recalled(number)).map(|f| f.model)
}

/// The sidebar's drive list, in the shape it had when it came from Get-PhysicalDisk.
pub fn drives() -> Value {
    let scan = scan();
    let lettered: Vec<&Volume> = scan.volumes.iter().filter(|v| !v.letters.is_empty()).collect();
    let roots: Vec<String> = lettered.iter().map(|v| v.path.clone()).collect();
    let infos = volumes(&roots);
    let list = scan.disks.iter().map(|(number, facts)| {
        let Some(f) = facts else {
            return json!({"id": number, "name": format!("Disk {number}"), "media": "Unspecified",
                "bus": "Unknown", "size": 0, "status": "Not responding", "serial": "", "firmware": "",
                "volumes": []});
        };
        let mut vols = Vec::new();
        for (v, info) in lettered.iter().zip(&infos) {
            let (Some((label, fs, size, free)), true) = (info, v.extents.iter().any(|e| e.0 == *number)) else {
                continue;
            };
            for letter in &v.letters {
                vols.push(json!({"letter": letter, "label": label, "fs": fs, "size": size, "free": free}));
            }
        }
        json!({
            "id": number, "name": shown_model(*number, &f.model), "media": f.media, "bus": f.bus, "size": f.size,
            "status": "", "serial": f.serial, "firmware": f.firmware, "volumes": vols,
        })
    });
    Value::Array(list.collect())
}

/// Locks a volume for this process alone, so nothing else reads or writes it, and
/// returns the handle holding the lock.
///
/// With `overwrite`, the volume is about to be replaced, so its file system is also
/// dismounted, even with files open: otherwise Windows would keep its picture of the
/// old file system and could write it back over the copy. When the handle closes,
/// Windows mounts whatever file system it then finds.
#[cfg(windows)]
pub fn lock_volume(path: &str, overwrite: bool) -> Result<File, String> {
    use std::os::windows::fs::OpenOptionsExt;
    let device = path.trim_end_matches('\\');
    let volume = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .share_mode(3)
        .open(device)
        .map_err(|e| format!("Could not open the volume: {e}."))?;
    if !overwrite {
        let locked = sys::ioctl(&volume, FSCTL_LOCK_VOLUME, &[], 0).is_ok();
        return if locked { Ok(volume) } else { Err("Files on it are open. Close them and try again.".into()) };
    }
    // Unmount first, then lock. Locking a mounted volume makes Windows ask every program
    // holding it open to let go, and waits for their answers, which a storage service
    // stalled by a misbehaving drive can take half a minute to give. After the unmount
    // nobody holds the volume, so the lock is immediate.
    sys::ioctl(&volume, FSCTL_DISMOUNT_VOLUME, &[], 0)
        .map_err(|e| format!("Could not unmount the volume: {e}"))?;
    // If the lock still fails, the unmount alone keeps the old file system off the
    // volume until this handle closes.
    let _ = sys::ioctl(&volume, FSCTL_LOCK_VOLUME, &[], 0);
    Ok(volume)
}

#[cfg(windows)]
pub fn set_label(root: &str, label: &str) -> Result<(), String> {
    authorize_path(root)?;
    let (root, label) = (root.to_string(), label.to_string());
    with_limit(format!("volume {root}"), move || sys::set_label(&root, &label))
        .ok_or("The volume did not answer.")?
        .map_err(|e| format!("Could not change the label: {e}."))
}

#[cfg(not(windows))]
pub fn set_label(_root: &str, _label: &str) -> Result<(), String> {
    Err("Only Windows is supported.".into())
}

/// Takes a disk offline or back online until the next restart, through the handle
/// used to write it. Windows unmounts the disk's volumes while it is offline.
#[cfg(windows)]
pub fn set_offline(disk: &File, offline: bool) -> std::io::Result<()> {
    set_attribute(disk, DISK_ATTRIBUTE_OFFLINE, offline)
}

const DISK_ATTRIBUTE_OFFLINE: u64 = crate::protect::OFFLINE;
const DISK_ATTRIBUTE_READ_ONLY: u64 = crate::protect::READ_ONLY;

/// Sets one disk attribute until the next restart; nothing is written to the disk.
#[cfg(windows)]
fn set_attribute(disk: &File, attribute: u64, on: bool) -> std::io::Result<()> {
    let input = crate::protect::attribute_request(attribute, on);
    sys::ioctl(disk, IOCTL_DISK_SET_DISK_ATTRIBUTES, &input, 0).map(|_| ())
}

#[cfg(windows)]
pub(crate) fn attribute_handle(number: u64) -> std::io::Result<File> {
    std::fs::OpenOptions::new().read(true).write(true).open(format!(r"\\.\PhysicalDrive{number}"))
}

/// A real disk, for the protection logic.
#[cfg(windows)]
struct RealDisk(u32);

#[cfg(windows)]
impl crate::protect::DiskControl for RealDisk {
    fn state(&mut self) -> Option<crate::protect::State> {
        let facts = read_disk(self.0)?;
        Some(crate::protect::State { offline: facts.offline, readonly: facts.protected, id: facts.identity })
    }
    fn set_offline(&mut self, on: bool) -> std::io::Result<()> {
        set_offline(&attribute_handle(self.0.into())?, on)
    }
    fn set_readonly(&mut self, on: bool) -> std::io::Result<()> {
        set_attribute(&attribute_handle(self.0.into())?, DISK_ATTRIBUTE_READ_ONLY, on)
    }
    fn held(&mut self) -> bool {
        let tables = tables();
        tables.iter().find(|t| t.number == self.0).is_some_and(|me| crate::protect::held_for_twin(me, &tables))
    }
}

/// Every disk's partition-table ID and whether it is offline.
#[cfg(windows)]
fn tables() -> Vec<crate::protect::Table> {
    sys::disk_numbers(MAX_DISKS)
        .into_iter()
        .filter_map(|number| {
            let f = read_disk(number)?;
            // Every disk with a readable table has a style; "RAW" with no answer to the
            // table query cannot be told apart from a copy.
            let id = f.table_read.then(|| (f.style, f.windows_id.clone()));
            Some(crate::protect::Table { number, id, offline: f.offline })
        })
        .collect()
}

/// Another online disk has this disk's ID, so Windows must not be asked to online it.
#[cfg(windows)]
pub(crate) fn online_twin(number: u32) -> bool {
    let tables = tables();
    let Some(me) = tables.iter().find(|t| t.number == number) else { return false };
    let as_offline = crate::protect::Table { number: u32::MAX, id: me.id.clone(), offline: true };
    let others: Vec<_> = tables.into_iter().filter(|t| t.number != number && !t.offline).collect();
    crate::protect::held_for_twin(&as_offline, &others)
}

/// A disk that was brought online while protected although a twin was: Windows answers
/// its size query with "write protected" and it vanishes from the list. Offline, it
/// answers again.
#[cfg(windows)]
fn unhide(number: u32) {
    let Ok(disk) = sys::query_handle(&format!(r"\\.\PhysicalDrive{number}")) else { return };
    let size = sys::ioctl(&disk, IOCTL_DISK_GET_DRIVE_GEOMETRY_EX, &[], 256);
    if size.is_err_and(|e| e.raw_os_error() == Some(19)) {
        if let Ok(disk) = attribute_handle(number.into()) {
            let _ = set_offline(&disk, true);
        }
    }
}

/// The recovery environment starts with every disk offline, so that Windows mounts
/// nothing and writes nothing (see the media build). This brings each disk online write
/// protected, or leaves it offline. Returns why, for each disk that is not usable.
#[cfg(windows)]
pub fn mount_read_only() -> Vec<String> {
    use crate::protect::Protection;
    let mut problems = Vec::new();
    sys::disk_numbers(MAX_DISKS).into_iter().for_each(unhide);
    for number in sys::disk_numbers(MAX_DISKS) {
        // Read for each disk: another program may have just been allowed to write one.
        match crate::protect::protect(&mut RealDisk(number), &crate::protect::allowed()) {
            Some(Protection::Offline) => problems.push(format!("Disk {number} could not be write-protected and was left offline.")),
            Some(Protection::Unprotected) => problems.push(format!("Disk {number} could not be write-protected. Its volumes are not opened.")),
            Some(Protection::Duplicate) => problems.push(format!("Disk {number} has the same disk ID as another disk and is kept offline. See the Disks page.")),
            _ => {}
        }
    }
    problems
}

/// Letters of volumes that must not be opened, because their disk is not write-protected.
#[cfg(windows)]
pub fn hidden_letters() -> Vec<String> {
    scan().hidden
}

/// A disk's attributes (bit 0 offline, bit 1 read-only), for the integration checks.
#[cfg(all(test, windows))]
pub(crate) fn attributes(number: u32) -> Option<u64> {
    let disk = sys::query_handle(&format!(r"\\.\PhysicalDrive{number}")).ok()?;
    sys::ioctl(&disk, IOCTL_DISK_GET_DISK_ATTRIBUTES, &[], 16).ok().filter(|a| a.len() >= 16).map(|a| le64(&a, 8))
}

/// Each question `read_disk` asks, with Windows' answer, for the integration checks.
#[cfg(all(test, windows))]
pub(crate) fn probe() {
    for number in sys::disk_numbers(MAX_DISKS) {
        let Ok(disk) = sys::query_handle(&format!(r"\\.\PhysicalDrive{number}")) else {
            println!("disk {number}: cannot be opened");
            continue;
        };
        let mut line = format!("disk {number}:");
        for (name, code, input, size) in [
            ("property", IOCTL_STORAGE_QUERY_PROPERTY, vec![0u8; 12], 1024),
            ("geometry", IOCTL_DISK_GET_DRIVE_GEOMETRY_EX, Vec::new(), 256),
            ("layout", IOCTL_DISK_GET_DRIVE_LAYOUT_EX, Vec::new(), 64 * 1024),
            ("writable", IOCTL_DISK_IS_WRITABLE, Vec::new(), 0),
            ("attributes", IOCTL_DISK_GET_DISK_ATTRIBUTES, Vec::new(), 16),
            ("verify", IOCTL_STORAGE_CHECK_VERIFY2, Vec::new(), 4),
        ] {
            match sys::ioctl(&disk, code, &input, size) {
                Ok(o) if name == "layout" => line.push_str(&format!(" layout=style {} count {} id {}", le32(&o, 0), le32(&o, 4), o[8..24].iter().map(|b| format!("{b:02x}")).collect::<String>())),
                Ok(o) if name == "attributes" => line.push_str(&format!(" attributes={}", le64(&o, 8))),
                Ok(_) => line.push_str(&format!(" {name}=ok")),
                Err(e) => line.push_str(&format!(" {name}=ERR({:?})", e.raw_os_error())),
            }
        }
        println!("{line} listed={}", read_disk(number).is_some());
    }
}

/// After a clone or restore: in the recovery environment a disk that now has the same
/// ID as an online one is not brought online, where Windows would rewrite that ID on
/// its own, or show the disk with nothing on it.
pub(crate) fn must_stay_offline(number: u32) -> bool {
    #[cfg(windows)]
    return crate::environment::is_winpe() && online_twin(number);
    #[cfg(not(windows))]
    {
        let _ = number;
        false
    }
}

/// Whether Windows keeps the disk offline right now.
pub(crate) fn is_offline(number: u32) -> bool {
    #[cfg(windows)]
    return read_disk(number).is_some_and(|f| f.offline);
    #[cfg(not(windows))]
    {
        let _ = number;
        false
    }
}

/// Removes a disk's write protection until restart, remounting its volumes. The person
/// has been asked about the device `seen` (the layout's "instance"): any other device,
/// even one under the same number, is refused.
#[cfg(windows)]
pub fn allow_writing(number: u32, seen: &str) -> Result<(), String> {
    let fail = |e: std::io::Error| format!("Disk {number} could not be made writable: {e}");
    let other = || format!("Disk {number} is not the disk you were asked about: it was removed or replaced. Press Refresh and try again.");
    // Opened first: the handle stays on this device even if the number is taken over.
    let disk = attribute_handle(number.into()).map_err(fail)?;
    // Identified through the handle whose attributes are about to change.
    let id = handle_identity(&disk).ok_or(format!("Disk {number} cannot be identified reliably, so writing to it cannot be allowed."))?;
    if id != seen {
        return Err(other());
    }
    // Recorded first, so a program scanning during the remount leaves the disk alone.
    crate::protect::allow(&id).map_err(fail)?;
    // A copy of an online disk stays offline: brought online, Windows would rewrite its
    // disk ID on its own. "Bring the disk online" does that, when asked.
    let copy = online_twin(number);
    // A card or stick may refuse to go offline; what counts is the state afterwards.
    let off = set_attribute(&disk, DISK_ATTRIBUTE_OFFLINE, true);
    let cleared = set_attribute(&disk, DISK_ATTRIBUTE_READ_ONLY, false);
    let on = if copy { Ok(()) } else { set_attribute(&disk, DISK_ATTRIBUTE_OFFLINE, false) };
    let now = read_disk(number).ok_or_else(other)?;
    if now.identity.as_deref() != Some(id.as_str()) {
        return Err(other());
    }
    if now.offline != copy || now.readonly {
        let why = [off, cleared, on].into_iter().filter_map(|r| r.err()).map(|e| e.to_string()).collect::<Vec<_>>();
        return Err(format!("Disk {number} is still {}. {}", if now.offline { "offline" } else { "write-protected" }, why.join(" ")));
    }
    remount_writable(number)
}

/// NTFS keeps a volume it mounted while the disk was protected read-only until it is
/// dismounted, whatever the disk now says. Dismounts each such volume (the next access
/// mounts it afresh) and checks that it took. A volume that cannot be asked is not
/// taken to be writable.
#[cfg(windows)]
fn remount_writable(number: u32) -> Result<(), String> {
    use crate::protect::VolumeState;
    const FSCTL_DISMOUNT_VOLUME: u32 = 0x0009_0020;
    let mut stuck = Vec::new();
    for attempt in 0..10 {
        std::thread::sleep(std::time::Duration::from_millis(500));
        stuck.clear();
        for v in scan().volumes.iter().filter(|v| v.extents.iter().any(|e| e.0 == number)) {
            let why = match sys::volume_state(&v.path) {
                VolumeState::Writable | VolumeState::NoFileSystem => continue,
                VolumeState::ReadOnly => "still write-protected".to_string(),
                VolumeState::Unknown(code) => format!("could not be checked, error {code}"),
            };
            let device = v.path.trim_end_matches('\\');
            if let Ok(volume) = std::fs::OpenOptions::new().read(true).write(true).open(device) {
                let _ = sys::ioctl(&volume, FSCTL_DISMOUNT_VOLUME, &[], 0);
            }
            stuck.push(format!("{} ({why})", v.letters.first().cloned().unwrap_or_else(|| v.path.clone())));
        }
        if stuck.is_empty() && attempt > 0 {
            return Ok(());
        }
    }
    if stuck.is_empty() {
        Ok(())
    } else {
        Err(format!("Disk {number} is writable, but its volumes are not confirmed writable: {}. Restart to clear this.", stuck.join(", ")))
    }
}

/// Asks Windows to read the disk's partition table again.
#[cfg(windows)]
pub fn reread(disk: &File) -> std::io::Result<()> {
    sys::ioctl(disk, IOCTL_DISK_UPDATE_PROPERTIES, &[], 0).map(|_| ())
}

#[cfg(test)]
mod tests {

    #[test]
    fn a_drive_shows_its_own_name_until_it_is_unplugged() {
        assert_eq!(shown_model(31, "JMS 578"), "JMS 578");
        set_own_name(31, " ST2000LM007-1R8174 ");
        assert_eq!(shown_model(31, "JMS 578"), "ST2000LM007-1R8174");
        set_nickname(31, "Travel drive");
        assert_eq!(shown_model(31, "JMS 578"), "Travel drive");
        set_nickname(31, " ");
        assert_eq!(shown_model(31, "JMS 578"), "ST2000LM007-1R8174");
        set_nickname(31, "Travel drive");
        keep_own_names(|n| n != 31);
        assert_eq!(shown_model(31, "JMS 578"), "JMS 578");
    }
    use super::*;

    /// Sets and clears both attributes on a scratch virtual disk and checks what Windows
    /// then reports. Changes only temporary attributes. As administrator, on an attached
    /// VHD: `DEWAKO_TEST_DISK=5 cargo test real_disk_attributes -- --ignored --nocapture`
    #[cfg(windows)]
    #[test]
    fn a_destination_is_rechecked_at_each_interval_and_a_refusal_stops_the_write() {
        use std::io::Write;
        use std::sync::atomic::{AtomicUsize, Ordering};
        static CALLS: AtomicUsize = AtomicUsize::new(0);
        fn refuse_third(_: &str) -> Result<(), String> {
            if CALLS.fetch_add(1, Ordering::SeqCst) >= 2 { Err("not allowed".into()) } else { Ok(()) }
        }
        let mut quiet = Watched { inner: Vec::new(), watch: DestinationWatch::with("X:", std::time::Duration::from_secs(3600), refuse_third) };
        for _ in 0..50 {
            quiet.write_all(b"data").unwrap();
        }
        assert_eq!(CALLS.load(Ordering::SeqCst), 0, "no re-check inside the interval");
        let mut busy = Watched { inner: Vec::new(), watch: DestinationWatch::with("X:", std::time::Duration::ZERO, refuse_third) };
        busy.write_all(b"1").unwrap();
        busy.write_all(b"2").unwrap();
        let err = busy.write_all(b"3").unwrap_err();
        assert!(err.to_string().contains("not allowed"));
        assert_eq!(busy.inner, b"12", "the refused write put nothing in the destination");
    }

    #[test]
    fn only_a_small_virtual_disk_that_is_not_the_system_may_be_erased_by_a_test() {
        let gb = 1u64 << 30;
        assert!(super::disposable("Msft Virtual Disk", 2 * gb, false).is_ok());
        assert!(super::disposable("Msft Virtual Disk ", 16 * gb, false).is_ok());
        for (model, size, system) in [
            ("INTEL SSDPEKKF512G8L", 2 * gb, false),
            ("Generic STORAGE DEVICE USB Device", 15 * gb, false),
            ("Msft Storage Space", 2 * gb, false),
            ("Some Virtual Disk", 2 * gb, false),
            ("Msft Virtual Disk", 17 * gb, false),
            ("Msft Virtual Disk", 0, false),
            ("Msft Virtual Disk", 2 * gb, true),
        ] {
            assert!(super::disposable(model, size, system).is_err(), "{model} {size} {system}");
        }
    }

    /// A name a person gave a drive can say anything, and so can the name a screen shows: the
    /// rule reads the model Windows reported, and a layout entry without one is refused.
    #[test]
    fn the_erase_rule_reads_the_windows_model_never_the_shown_name() {
        let gb = 1u64 << 30;
        let entry = |shown: &str, windows: Option<&str>| {
            let mut d = serde_json::json!({"number": 7, "model": shown, "size": 2 * gb, "system": false});
            if let Some(w) = windows {
                d["windows_model"] = serde_json::json!(w);
            }
            d
        };
        // A physical drive nicknamed like a virtual disk is refused.
        assert!(super::disposable_entry(&entry("Msft Virtual Disk", Some("Samsung SSD 990 PRO"))).is_err());
        // A virtual disk nicknamed anything is accepted: only the Windows model counts.
        assert!(super::disposable_entry(&entry("My backup drive", Some("Msft Virtual Disk"))).is_ok());
        // No Windows model in the entry: refused, whatever the shown name says.
        assert!(super::disposable_entry(&entry("Msft Virtual Disk", None)).is_err());
        assert_eq!(super::windows_model(&entry("Msft Virtual Disk", None)), "");
        assert_eq!(super::windows_model(&entry("x", Some("Samsung SSD 990 PRO"))), "Samsung SSD 990 PRO");
    }

    /// Reads only: every disk the layout lists carries the model Windows reported.
    #[cfg(windows)]
    #[test]
    #[ignore]
    fn every_listed_disk_carries_its_windows_model() {
        let layout = super::layout();
        let disks = layout.as_array().unwrap();
        assert!(!disks.is_empty());
        for d in disks {
            assert!(d["windows_model"].is_string(), "disk {} has no windows_model", d["number"]);
            if d["responding"] == true {
                assert!(!super::windows_model(d).trim().is_empty(), "disk {} answers but reports no model", d["number"]);
            }
        }
    }

    /// Reads only: says which of the machine's disks a destructive test would accept.
    #[cfg(windows)]
    #[test]
    #[ignore]
    fn print_disposable() {
        for d in super::layout().as_array().unwrap() {
            let (model, size) = (super::windows_model(d), d["size"].as_u64().unwrap_or(0));
            let verdict = super::disposable(model, size, d["system"].as_bool().unwrap_or(true));
            println!("disk {} {} {} GB: {}", d["number"], model, size >> 30, verdict.map_or_else(|e| format!("refused, {e}"), |_| "ACCEPTED".into()));
        }
    }

    #[test]
    #[ignore]
    fn real_disk_attributes() {
        use crate::protect::{READ_ONLY, attribute_request};
        let number: u32 = std::env::var("DEWAKO_TEST_DISK").unwrap().parse().unwrap();
        let facts = read_disk(number).expect("no such disk");
        assert!(facts.model.contains("Virtual Disk"), "disk {number} is {}, not a virtual disk", facts.model);
        let id = facts.identity.expect("no identity");
        let handle = attribute_handle(number.into()).unwrap();
        for (offline, readonly) in [(true, false), (true, true), (false, true), (false, false), (true, true), (false, false)] {
            set_attribute(&handle, DISK_ATTRIBUTE_OFFLINE, offline).unwrap();
            set_attribute(&handle, DISK_ATTRIBUTE_READ_ONLY, readonly).unwrap();
            let now = read_disk(number).expect("the disk went away");
            println!("set offline={offline} readonly={readonly}: offline={} readonly={} confirmed={}", now.offline, now.readonly, now.protected);
            assert_eq!((now.offline, now.protected), (offline, readonly));
            if !offline {
                assert_eq!(now.readonly, readonly);
            }
            assert_eq!(now.identity.as_deref(), Some(id.as_str()), "the identity changed with the attributes");
        }
        // What the reference page asks for, sizeof(GET_DISK_ATTRIBUTES), for the record.
        let mut documented = attribute_request(READ_ONLY, false);
        documented[..4].copy_from_slice(&16u32.to_le_bytes());
        println!("version 16 (as documented): {:?}", sys::ioctl(&handle, IOCTL_DISK_SET_DISK_ATTRIBUTES, &documented, 0).map(|_| ()).map_err(|e| e.to_string()));
        println!("identity {id}");
    }

    /// Runs the protection on one real disk, for hardware that no VM can stand in for, and
    /// then undoes it. Changes only temporary disk attributes. As administrator:
    /// `DEWAKO_TEST_DISK=2 DEWAKO_TEST_MODEL=SDHC cargo test real_protect_disk -- --ignored --nocapture`
    /// Set DEWAKO_TEST_ACTION=release to only undo.
    #[cfg(windows)]
    #[test]
    #[ignore]
    fn real_protect_disk() {
        use crate::protect::DiskControl;
        let number: u32 = std::env::var("DEWAKO_TEST_DISK").unwrap().parse().unwrap();
        let model = std::env::var("DEWAKO_TEST_MODEL").unwrap();
        let facts = read_disk(number).expect("no such disk");
        assert!(facts.model.contains(&model), "disk {number} is {}, not {model}", facts.model);
        let mut disk = RealDisk(number);
        let say = |disk: &mut RealDisk, when: &str| {
            let s = disk.state().expect("the disk went away");
            println!("{when}: offline={} readonly={}", s.offline, s.readonly);
        };
        say(&mut disk, "before");
        if std::env::var("DEWAKO_TEST_ACTION").as_deref() != Ok("release") {
            println!("result: {:?}", crate::protect::protect(&mut disk, &Default::default()));
            say(&mut disk, "protected");
            println!("take offline: {:?}", disk.set_offline(true).map_err(|e| e.to_string()));
            say(&mut disk, "after offline request");
            if std::env::var("DEWAKO_TEST_ACTION").as_deref() == Ok("keep") {
                disk.set_offline(false).ok();
                return;
            }
        }
        println!("online: {:?}", disk.set_offline(false).map_err(|e| e.to_string()));
        println!("writable: {:?}", disk.set_readonly(false).map_err(|e| e.to_string()));
        println!("remount: {:?}", remount_writable(number));
        say(&mut disk, "released");
    }

    fn descriptor(vendor: &str, product: &str, revision: &str, serial: &str, bus: u32) -> Vec<u8> {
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
        add(&mut d, 20, revision);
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

    /// GUID bytes for a GUID string, in Windows' byte order.
    fn guid_bytes(text: &str) -> [u8; 16] {
        let hex: String = text.chars().filter(|c| *c != '-').collect();
        let b: Vec<u8> = (0..16).map(|i| u8::from_str_radix(&hex[2 * i..2 * i + 2], 16).unwrap()).collect();
        let mut out = [0u8; 16];
        out[..4].copy_from_slice(&[b[3], b[2], b[1], b[0]]);
        out[4..6].copy_from_slice(&[b[5], b[4]]);
        out[6..8].copy_from_slice(&[b[7], b[6]]);
        out[8..].copy_from_slice(&b[8..]);
        out
    }

    fn entry(gpt: bool, number: u32, offset: u64, size: u64, kind: &[u8]) -> Vec<u8> {
        let mut e = vec![0u8; 144];
        e[0] = u8::from(gpt);
        e[8..16].copy_from_slice(&offset.to_le_bytes());
        e[16..24].copy_from_slice(&size.to_le_bytes());
        e[24..28].copy_from_slice(&number.to_le_bytes());
        e[32..32 + kind.len()].copy_from_slice(kind);
        e
    }

    #[test]
    fn partition_types_are_named_from_the_public_lists() {
        assert_eq!(gpt_type_name("c12a7328-f81f-11d2-ba4b-00a0c93ec93b"), "EFI system");
        assert_eq!(gpt_type_name("0fc63daf-8483-4772-8e79-3d69d8477de4"), "Linux file system");
        assert_eq!(gpt_type_name("e75caf8f-f680-4cee-afa3-b001e56efc2d"), "Storage Spaces member");
        assert_eq!(mbr_type_name(0x83), "Linux");
        assert_eq!(mbr_type_name(0x07), "NTFS, exFAT or ReFS");
        assert_eq!(managed_by(&["Basic data"]), "");
        assert!(managed_by(&[mbr_type_name(0x42)]).contains("dynamic disk"));
        assert!(managed_by(&[gpt_type_name("af9b60a0-1431-4f62-bc68-3311714a69ad")]).contains("dynamic disk"));
        assert!(managed_by(&[gpt_type_name("e75caf8f-f680-4cee-afa3-b001e56efc2d")]).contains("Storage Spaces"));
    }

    #[test]
    fn guids_print_as_windows_prints_them() {
        let text = "c12a7328-f81f-11d2-ba4b-00a0c93ec93b";
        assert_eq!(guid(&guid_bytes(text)), text);
    }

    #[test]
    fn a_gpt_disk_and_its_partitions_are_decoded() {
        let disk_guid = "b5bcd2ba-3ad4-440f-8d63-6dc14124f8b1";
        let mut layout = vec![0u8; 48];
        layout[0] = 1;
        layout[4] = 4;
        layout[8..24].copy_from_slice(&guid_bytes(disk_guid));
        layout[24..32].copy_from_slice(&17408u64.to_le_bytes());
        layout[32..40].copy_from_slice(&(1000 * MIB).to_le_bytes());
        // Out of order on purpose: the result is sorted by offset.
        layout.extend(entry(true, 3, 200 * MIB, 300 * MIB, &guid_bytes("ebd0a0a2-b9e5-4433-87c0-68b6b72699c7")));
        layout.extend(entry(true, 1, MIB, 100 * MIB, &guid_bytes("c12a7328-f81f-11d2-ba4b-00a0c93ec93b")));
        layout.extend(entry(true, 2, 101 * MIB, 16 * MIB, &guid_bytes("e3c9e316-0b5c-4db8-817d-f92df00215ae")));
        layout.extend(entry(true, 4, 900 * MIB, 50 * MIB, &guid_bytes("de94bba4-06d1-4d40-a16a-bfd50179d6ac")));
        let f = decode(
            &descriptor("", "Samsung SSD 970  ", "2B2QEXM7", " S123 ", 17),
            &geometry(1001 * MIB, 512),
            Some(&layout),
            true,
            Some(false),
        );
        assert_eq!((f.model.as_str(), f.serial.as_str(), f.firmware.as_str()), ("Samsung SSD 970", "S123", "2B2QEXM7"));
        assert_eq!((f.bus, f.media, f.style, f.readonly), ("NVMe", "SSD", "GPT", false));
        assert_eq!(f.windows_id, format!("{{{disk_guid}}}"));
        assert_eq!(f.usable, (17408, 17408 + 1000 * MIB));
        let kinds: Vec<_> = f.parts.iter().map(|p| (p.number, p.kind)).collect();
        assert_eq!(kinds, [(1, "System"), (2, "Reserved"), (3, "Basic"), (4, "Recovery")]);
        // Gaps: 117..200 MiB (83), 500..900 MiB (400), 950 MiB..end (50).
        assert_eq!(largest_free(&f.parts, f.usable), 400 * MIB);
    }

    #[test]
    fn every_unallocated_gap_is_listed_in_disk_order_on_mib_boundaries() {
        let part = |offset: u64, size: u64| Part { number: 1, offset, size, kind: "Basic", name: "Basic data", active: false };
        // A 1 TB disk with one 500 GB partition at the start: the rest is one region.
        let parts = [part(MIB, 500_000 * MIB)];
        assert_eq!(free_regions(&parts, &[], (17408, 1_000_000 * MIB)), [(500_001 * MIB, 499_999 * MIB)]);
        // Gaps before, between and after; a gap under 1 MiB is only alignment.
        let parts = [part(10 * MIB, 10 * MIB), part(20 * MIB + 4096, 10 * MIB), part(40 * MIB, 10 * MIB)];
        assert_eq!(
            free_regions(&parts, &[], (17408, 100 * MIB)),
            [(MIB, 9 * MIB), (31 * MIB, 9 * MIB), (50 * MIB, 50 * MIB)]
        );
        // Nothing free on a full disk.
        assert!(free_regions(&[part(MIB, 99 * MIB)], &[], (17408, 100 * MIB)).is_empty());
        // Free space inside an MBR extended container is not offered for a primary partition.
        let parts = [part(MIB, 10 * MIB), part(22 * MIB, 5 * MIB)];
        assert_eq!(free_regions(&parts, &[(21 * MIB, 40 * MIB)], (512, 100 * MIB)), [(11 * MIB, 10 * MIB), (40 * MIB, 60 * MIB)]);
    }

    #[test]
    fn mbr_partitions_skip_empty_slots_and_containers() {
        let mut layout = vec![0u8; 48];
        layout[4] = 4;
        layout[8..12].copy_from_slice(&0x6106_EAAEu32.to_le_bytes());
        let mut ntfs = entry(false, 1, MIB, 100 * MIB, &[0x07]);
        ntfs[33] = 1; // active
        layout.extend(ntfs);
        layout.extend(entry(false, 0, 101 * MIB, 50 * MIB, &[0x0F])); // extended container
        layout.extend(entry(false, 5, 102 * MIB, 40 * MIB, &[0x0C]));
        layout.extend(entry(false, 0, 0, 0, &[0])); // unused
        let f = decode(&descriptor("WD", "Elements", "", "", 7), &geometry(200 * MIB, 512), Some(&layout), false, Some(true));
        assert_eq!((f.model.as_str(), f.bus, f.media), ("WD Elements", "USB", "HDD"));
        assert_eq!((f.style, f.disk_id.as_str(), f.windows_id.as_str()), ("MBR", "6106EAAE", "1627843246"));
        assert!(f.readonly);
        assert_eq!(
            f.parts,
            [
                Part { number: 1, offset: MIB, size: 100 * MIB, kind: "IFS", name: "NTFS, exFAT or ReFS", active: true },
                Part { number: 5, offset: 102 * MIB, size: 40 * MIB, kind: "FAT32 XINT13", name: "FAT32 (LBA)", active: false },
            ]
        );
        assert_eq!(largest_free(&f.parts, f.usable), 58 * MIB);
    }

    #[test]
    fn a_written_layout_replaces_the_saved_partitions_of_a_slow_disk() {
        let d = 9001;
        let gpt_layout = |entries: &[Vec<u8>]| {
            let mut l = vec![0u8; 48];
            l[0] = 1;
            l[4..8].copy_from_slice(&(entries.len() as u32).to_le_bytes());
            entries.iter().for_each(|e| l.extend(e));
            l
        };
        let old = gpt_layout(&[entry(true, 1, 1 << 20, 100 << 20, &[0xA2; 16]), entry(true, 2, 101 << 20, 50 << 20, &[0xA2; 16])]);
        remember(d, Some(Facts { parts: parts(&old), ..Facts::default() }));
        let new = gpt_layout(&[entry(true, 2, 101 << 20, 50 << 20, &[0xA2; 16])]);
        note_layout(d, &new);
        let shown = recalled(d).unwrap();
        assert!(shown.slow);
        assert_eq!(shown.parts.iter().map(|p| p.offset).collect::<Vec<_>>(), vec![101 << 20]);
        forget(d);
        assert!(recalled(d).is_none());
    }

    #[test]
    fn a_blank_disk_has_no_partitions() {
        let f = decode(&descriptor("", "Blank", "", "", 99), &geometry(64 * MIB, 4096), None, true, None);
        assert_eq!((f.style, f.bus, f.media, f.sector), ("RAW", "Unknown", "Unspecified", 4096));
        assert!(f.parts.is_empty() && f.windows_id.is_empty());
        assert_eq!(largest_free(&[], (4096, 64 * MIB)), 63 * MIB);
    }

    /// Prints this computer's disks and how long each list took:
    /// `cargo test time_disk_lists -- --ignored --nocapture`.
    #[test]
    #[ignore]
    fn time_disk_lists() {
        for (name, read) in [("clone list", list as fn() -> Value), ("partition layout", layout), ("drive list", drives)] {
            let started = std::time::Instant::now();
            let value = read();
            println!("{name} {:.1}s: {value}", started.elapsed().as_secs_f64());
        }
    }

    /// Times each driver request on one disk: DEWAKO_PROBE_DISK=n
    /// Prints each disk's offline state, duplicate and free regions. Reads only:
    /// `cargo test print_layout -- --ignored --nocapture`.
    #[test]
    #[ignore]
    fn print_layout() {
        for d in layout().as_array().unwrap() {
            println!("disk {} {} {} offline={} duplicate_of={} free={}", d["number"], d["model"], d["style"], d["offline"], d["duplicate_of"], d["free"]);
        }
    }

    /// `cargo test probe_disk -- --ignored --nocapture`.
    #[cfg(windows)]
    #[test]
    #[ignore]
    fn probe_disk() {
        let n: u32 = std::env::var("DEWAKO_PROBE_DISK").unwrap().parse().unwrap();
        let t = std::time::Instant::now();
        let lap = |name: &str, ok: bool| println!("{:>6.1}s {name} {ok}", t.elapsed().as_secs_f64());
        let disk = sys::query_handle(&format!(r"\\.\PhysicalDrive{n}"));
        lap("open", disk.is_ok());
        let disk = disk.unwrap();
        lap("descriptor", sys::ioctl(&disk, IOCTL_STORAGE_QUERY_PROPERTY, &[0u8; 12], 1024).is_ok());
        let g = sys::ioctl(&disk, IOCTL_DISK_GET_DRIVE_GEOMETRY_EX, &[], 256);
        lap("geometry", g.is_ok());
        if let Ok(g) = g {
            println!("        size {} sector {}", le64(&g, 24), le32(&g, 20));
        }
        lap("layout", sys::ioctl(&disk, IOCTL_DISK_GET_DRIVE_LAYOUT_EX, &[], 64 * 1024).is_ok());
        lap("writable", sys::ioctl(&disk, IOCTL_DISK_IS_WRITABLE, &[], 0).is_ok());
        let mut q = [0u8; 12];
        q[0] = 7;
        lap("seek penalty", sys::ioctl(&disk, IOCTL_STORAGE_QUERY_PROPERTY, &q, 12).is_ok());
        if let Some(f) = read_disk(n) {
            lap("read again", true);
            println!("        {} {} id {}", f.model, f.style, f.windows_id);
            for p in &f.parts {
                println!("        #{} @{} MB {} MB {}", p.number, p.offset >> 20, p.size >> 20, p.kind);
            }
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
