//! Disposable virtual disks (VHDX) through virtdisk.dll: the restore test and browsing
//! a partition from an image archive both restore into one, never into a real disk.
//!
//! The disk is attached without PERMANENT_LIFETIME, so Windows detaches it as soon as
//! the handle closes, also if the app ends unexpectedly. `TempDisk` deletes its file
//! when dropped.
use std::path::{Path, PathBuf};

#[repr(C)]
#[derive(Clone, Copy)]
struct Guid([u8; 16]);

#[repr(C)]
#[derive(Clone, Copy)]
struct StorageType {
    device_id: u32,
    vendor: Guid,
}

const VHDX: u32 = 3;
// {EC984AEC-A0F9-47E9-901F-71415A66345B}
const MICROSOFT: Guid = Guid([0xEC, 0x4A, 0x98, 0xEC, 0xF9, 0xA0, 0xE9, 0x47, 0x90, 0x1F, 0x71, 0x41, 0x5A, 0x66, 0x34, 0x5B]);

#[repr(C)]
struct CreateV2 {
    version: u32,
    /// The parameter union is 8-byte aligned: UniqueId is at offset 8.
    _pad: u32,
    unique_id: Guid,
    maximum_size: u64,
    block_size: u32,
    sector_size: u32,
    physical_sector_size: u32,
    parent_path: *const u16,
    source_path: *const u16,
    open_flags: u32,
    parent_type: StorageType,
    source_type: StorageType,
    resiliency: Guid,
}

#[repr(C)]
struct OpenV2 {
    version: u32,
    get_info_only: i32,
    read_only: i32,
    resiliency: Guid,
}

#[repr(C)]
struct AttachV1 {
    version: u32,
    reserved: u32,
    /// Room for the larger versions' fields, left zero.
    _more: [u64; 2],
}

// The layouts Windows expects (x64).
const _: () = assert!(std::mem::size_of::<CreateV2>() == 128);
const _: () = assert!(std::mem::offset_of!(CreateV2, maximum_size) == 24);
const _: () = assert!(std::mem::offset_of!(CreateV2, parent_path) == 48);
const _: () = assert!(std::mem::offset_of!(CreateV2, parent_type) == 68);
const _: () = assert!(std::mem::offset_of!(CreateV2, resiliency) == 108);

#[link(name = "virtdisk")]
unsafe extern "system" {
    fn CreateVirtualDisk(
        storage: *const StorageType,
        path: *const u16,
        access: u32,
        security: *const u8,
        flags: u32,
        provider_flags: u32,
        params: *const CreateV2,
        overlapped: *const u8,
        handle: *mut isize,
    ) -> u32;
    fn OpenVirtualDisk(storage: *const StorageType, path: *const u16, access: u32, flags: u32, params: *const OpenV2, handle: *mut isize) -> u32;
    fn AttachVirtualDisk(handle: isize, security: *const u8, flags: u32, provider_flags: u32, params: *const AttachV1, overlapped: *const u8) -> u32;
    fn DetachVirtualDisk(handle: isize, flags: u32, provider_flags: u32) -> u32;
    fn GetVirtualDiskPhysicalPath(handle: isize, size: *mut u32, path: *mut u16) -> u32;
}

#[link(name = "kernel32")]
unsafe extern "system" {
    fn CloseHandle(h: *mut std::ffi::c_void) -> i32;
}

const ATTACH_READ_ONLY: u32 = 1;
const ATTACH_NO_DRIVE_LETTER: u32 = 2;

fn wide(s: &Path) -> Vec<u16> {
    use std::os::windows::ffi::OsStrExt;
    s.as_os_str().encode_wide().chain(Some(0)).collect()
}

fn err(what: &str, code: u32) -> String {
    let hint = match code {
        5 => " (access denied: run the app as administrator)",
        32 => " (the file is in use)",
        80 | 183 => " (the file already exists)",
        112 => " (not enough free space)",
        _ => "",
    };
    format!("{what} failed with Windows error {code}{hint}.")
}

/// An open virtual disk; detached when dropped.
pub struct Vhd {
    handle: isize,
    pub path: PathBuf,
    attached: bool,
}

impl Vhd {
    /// Creates a dynamically expanding VHDX of `size` bytes with `sector`-byte logical
    /// sectors (512 or 4096). The file must not exist.
    pub fn create(path: &Path, size: u64, sector: u32) -> Result<Vhd, String> {
        if ![512, 4096].contains(&sector) {
            return Err("Virtual disks have 512- or 4096-byte sectors.".into());
        }
        if path.exists() {
            return Err(format!("{} already exists.", path.display()));
        }
        let storage = StorageType { device_id: VHDX, vendor: MICROSOFT };
        let none = StorageType { device_id: 0, vendor: Guid([0; 16]) };
        let size = size.div_ceil(1 << 20) << 20;
        let params = CreateV2 {
            version: 2,
            _pad: 0,
            unique_id: Guid([0; 16]),
            maximum_size: size,
            block_size: 0,
            sector_size: sector,
            physical_sector_size: 4096,
            parent_path: std::ptr::null(),
            source_path: std::ptr::null(),
            open_flags: 0,
            parent_type: none,
            source_type: none,
            resiliency: Guid([0; 16]),
        };
        let p = wide(path);
        let mut handle = 0isize;
        // SAFETY: every pointer is valid for the call; version-2 parameters with access NONE.
        let r = unsafe { CreateVirtualDisk(&storage, p.as_ptr(), 0, std::ptr::null(), 0, 0, &params, std::ptr::null(), &mut handle) };
        if r != 0 {
            return Err(err("Creating the virtual disk", r));
        }
        Ok(Vhd { handle, path: path.to_path_buf(), attached: false })
    }

    pub fn open(path: &Path) -> Result<Vhd, String> {
        let storage = StorageType { device_id: VHDX, vendor: MICROSOFT };
        let params = OpenV2 { version: 2, get_info_only: 0, read_only: 0, resiliency: Guid([0; 16]) };
        let p = wide(path);
        let mut handle = 0isize;
        // SAFETY: valid pointers; version-2 parameters.
        let r = unsafe { OpenVirtualDisk(&storage, p.as_ptr(), 0, 0, &params, &mut handle) };
        if r != 0 {
            return Err(err("Opening the virtual disk", r));
        }
        Ok(Vhd { handle, path: path.to_path_buf(), attached: false })
    }

    /// Attaches the disk for this process's lifetime at most. Returns
    /// `\\.\PhysicalDriveN`.
    pub fn attach(&mut self, read_only: bool, letters: bool) -> Result<String, String> {
        let params = AttachV1 { version: 1, reserved: 0, _more: [0; 2] };
        let flags = if read_only { ATTACH_READ_ONLY } else { 0 } | if letters { 0 } else { ATTACH_NO_DRIVE_LETTER };
        // SAFETY: an open handle and valid parameters.
        let r = unsafe { AttachVirtualDisk(self.handle, std::ptr::null(), flags, 0, &params, std::ptr::null()) };
        if r != 0 {
            return Err(err("Attaching the virtual disk", r));
        }
        self.attached = true;
        self.physical_path()
    }

    pub fn physical_path(&self) -> Result<String, String> {
        let mut buf = [0u16; 260];
        let mut size = (buf.len() * 2) as u32;
        // SAFETY: the buffer and its size in bytes.
        let r = unsafe { GetVirtualDiskPhysicalPath(self.handle, &mut size, buf.as_mut_ptr()) };
        if r != 0 {
            return Err(err("Finding the attached virtual disk", r));
        }
        let end = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
        Ok(String::from_utf16_lossy(&buf[..end]))
    }

    /// The disk number in `\\.\PhysicalDriveN`.
    pub fn number(&self) -> Result<u32, String> {
        let p = self.physical_path()?;
        p.trim_start_matches(r"\\.\PhysicalDrive").parse().map_err(|_| format!("Unexpected virtual disk path {p}"))
    }

    pub fn detach(&mut self) -> Result<(), String> {
        if !self.attached {
            return Ok(());
        }
        // SAFETY: an open handle.
        let r = unsafe { DetachVirtualDisk(self.handle, 0, 0) };
        if r != 0 {
            return Err(err("Detaching the virtual disk", r));
        }
        self.attached = false;
        Ok(())
    }
}

impl Drop for Vhd {
    fn drop(&mut self) {
        let _ = self.detach();
        // SAFETY: the handle came from CreateVirtualDisk/OpenVirtualDisk.
        unsafe { CloseHandle(self.handle as *mut std::ffi::c_void) };
    }
}

/// A virtual disk whose file is deleted when it is dropped.
pub struct TempDisk {
    pub vhd: Option<Vhd>,
    pub path: PathBuf,
}

impl TempDisk {
    pub fn create(folder: &Path, size: u64, sector: u32) -> Result<TempDisk, String> {
        std::fs::create_dir_all(folder).map_err(|e| format!("{}: {e}", folder.display()))?;
        let name = format!("dewako-restore-test-{}.vhdx", hex(&super::crypto::random::<6>()));
        let path = folder.join(name);
        let vhd = Vhd::create(&path, size, sector)?;
        Ok(TempDisk { vhd: Some(vhd), path })
    }
}

impl Drop for TempDisk {
    fn drop(&mut self) {
        drop(self.vhd.take());
        let _ = std::fs::remove_file(&self.path);
    }
}

pub fn hex(b: &[u8]) -> String {
    b.iter().map(|x| format!("{x:02x}")).collect()
}

/// Opens an attached virtual disk's device for reading and writing. It is a fresh,
/// empty disk with no volumes, so nothing else is using it.
pub fn open_rw(physical: &str) -> Result<crate::storage::device::Disk, String> {
    use std::os::windows::fs::OpenOptionsExt;
    let mut last = String::new();
    // The device can take a moment to appear after attaching.
    for _ in 0..50 {
        match std::fs::OpenOptions::new().read(true).write(true).share_mode(3).open(physical) {
            Ok(file) => {
                let (sector, length) = crate::storage::engine::geometry(&file)?;
                return Ok(crate::storage::device::Disk { file, length, sector });
            }
            Err(e) => last = e.to_string(),
        }
        std::thread::sleep(std::time::Duration::from_millis(100));
    }
    Err(format!("Could not open the virtual disk {physical}: {last}"))
}
