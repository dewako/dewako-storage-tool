//! Where the app runs and where it keeps what must survive: the installed Windows
//! desktop or the Dewako Storage Suite recovery environment (WinPE).
//!
//! WinPE runs from a RAM disk (X:), so nothing written there survives a restart. In
//! WinPE the app keeps its journals and its recovery log only in a folder on a real disk
//! that the user chose (`DEWAKO_DATA_DIR`, set by the recovery launcher), and refuses
//! to start an operation that needs a journal until one is chosen.
//!
//! The recovery log is one JSON object per line. Callers pass only facts that are safe to
//! keep: never a password, a recovery key or archive contents.
use serde_json::{json, Value};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

pub const PRODUCT: &str = "Dewako Storage Suite";
pub const VERSION: &str = env!("CARGO_PKG_VERSION");
/// The folder name under %LOCALAPPDATA% on installed Windows. It keeps the old product
/// name so journals of interrupted operations made by earlier versions are still found.
const LEGACY_FOLDER: &str = "Dewako Storage Tool";
/// The folder made on the disk the user picks for logs and journals in WinPE.
pub const RECOVERY_FOLDER: &str = "DewakoSuite";
/// A file at the root of the recovery media, so the media can be found and protected.
pub const MEDIA_MARKER: &str = r"DewakoSuite\media.id";

#[cfg(windows)]
mod sys {
    #[link(name = "advapi32")]
    unsafe extern "system" {
        pub fn RegOpenKeyExW(key: isize, sub: *const u16, options: u32, sam: u32, out: *mut isize) -> i32;
        pub fn RegCloseKey(key: isize) -> i32;
        pub fn RegGetValueW(key: isize, sub: *const u16, value: *const u16, flags: u32, kind: *mut u32, data: *mut std::ffi::c_void, size: *mut u32) -> i32;
    }
    pub const HKLM: isize = 0x8000_0002u32 as i32 as isize;
    pub fn wide(s: &str) -> Vec<u16> {
        s.encode_utf16().chain(Some(0)).collect()
    }
    /// True if the key exists under HKEY_LOCAL_MACHINE.
    pub fn key_exists(path: &str) -> bool {
        let p = wide(path);
        let mut k = 0isize;
        // SAFETY: valid NUL-terminated name and an out pointer to a local.
        let r = unsafe { RegOpenKeyExW(HKLM, p.as_ptr(), 0, 0x20019, &mut k) };
        if r == 0 {
            // SAFETY: the key was opened above.
            unsafe { RegCloseKey(k) };
        }
        r == 0
    }
    pub fn string(path: &str, name: &str) -> Option<String> {
        let (p, n) = (wide(path), wide(name));
        let mut buf = [0u16; 512];
        let mut size = (buf.len() * 2) as u32;
        // SAFETY: the buffer and its size in bytes are passed together.
        let r = unsafe { RegGetValueW(HKLM, p.as_ptr(), n.as_ptr(), 0x2, std::ptr::null_mut(), buf.as_mut_ptr().cast(), &mut size) };
        (r == 0).then(|| String::from_utf16_lossy(&buf[..buf.iter().position(|&c| c == 0).unwrap_or(0)]))
    }
    pub fn dword(path: &str, name: &str) -> Option<u32> {
        let (p, n) = (wide(path), wide(name));
        let mut v = 0u32;
        let mut size = 4u32;
        // SAFETY: a u32 and its size are passed together.
        let r = unsafe { RegGetValueW(HKLM, p.as_ptr(), n.as_ptr(), 0x10, std::ptr::null_mut(), (&mut v as *mut u32).cast(), &mut size) };
        (r == 0).then_some(v)
    }
}

/// True inside Windows PE. WinPE marks itself with the MiniNT key; DEWAKO_WINPE=1
/// forces it for tests on ordinary Windows.
pub fn is_winpe() -> bool {
    if let Ok(v) = std::env::var("DEWAKO_WINPE") {
        return v == "1";
    }
    #[cfg(windows)]
    {
        sys::key_exists(r"SYSTEM\CurrentControlSet\Control\MiniNT")
    }
    #[cfg(not(windows))]
    {
        false
    }
}

pub fn edition() -> &'static str {
    if is_winpe() { "WinPE recovery environment" } else { "Windows" }
}

/// The drive Windows (or WinPE) runs from, such as `C:` or `X:`.
fn system_drive() -> String {
    std::env::var("SystemDrive").unwrap_or_else(|_| "C:".into()).to_uppercase()
}

/// True if `path` is on WinPE's RAM disk, where nothing survives a restart.
pub fn on_ram_disk(path: &Path) -> bool {
    is_winpe() && on_drive(path, &system_drive())
}

fn on_drive(path: &Path, drive: &str) -> bool {
    path.to_string_lossy().to_uppercase().starts_with(&drive.to_uppercase())
}

/// The folder for journals and logs. Installed Windows: %LOCALAPPDATA%\Dewako Storage
/// Tool (unchanged, so older journals are found). WinPE: only the folder the user chose
/// on a real disk; never X:.
pub fn data_dir() -> Result<PathBuf, String> {
    choose_data_dir(is_winpe(), std::env::var("DEWAKO_DATA_DIR").ok(), &system_drive(), std::env::var_os("LOCALAPPDATA").map(PathBuf::from))
}

fn choose_data_dir(winpe: bool, chosen: Option<String>, system_drive: &str, local: Option<PathBuf>) -> Result<PathBuf, String> {
    if let Some(d) = chosen.filter(|d| !d.is_empty()) {
        let p = PathBuf::from(d);
        if winpe && on_drive(&p, system_drive) {
            return Err(format!("{} is on the recovery environment's RAM disk and would be lost at restart. Choose a folder on a real disk in the launcher (Log folder).", p.display()));
        }
        return Ok(p);
    }
    if winpe {
        return Err("No folder for logs and journals has been chosen. In the Dewako launcher, choose a disk for logs (Log folder), then start this again.".into());
    }
    Ok(local.ok_or("No app data folder.")?.join(LEGACY_FOLDER))
}

/// The face the native windows use. WinPE ships Segoe UI without its regular weight, and
/// Windows then picks the italic; its Semilight is there and looks the same.
pub fn ui_font() -> &'static str {
    if is_winpe() { "Segoe UI Semilight" } else { "Segoe UI" }
}

// ================================================================ recovery log

static LOG: Mutex<()> = Mutex::new(());

/// The log file for today, in the data folder. None when there is no persistent folder.
pub fn log_file() -> Option<PathBuf> {
    let dir = data_dir().ok()?.join("logs");
    let day = crate::journal::now() / 86_400;
    Some(dir.join(format!("dewako-{}.jsonl", civil_date(day))))
}

/// Days since 1970 as YYYY-MM-DD (UTC).
fn civil_date(days: u64) -> String {
    // Howard Hinnant's civil-from-days.
    let z = days as i64 + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = yoe + era * 400 + i64::from(m <= 2);
    format!("{y:04}-{m:02}-{d:02}")
}

/// Appends one event to the recovery log. Never fails the caller: a log that cannot be
/// written is reported once on stderr and otherwise ignored.
pub fn log(event: &str, fields: Value) {
    let Some(path) = log_file() else { return };
    let mut line = json!({
        "time": crate::journal::now(),
        "product": PRODUCT, "version": VERSION, "edition": edition(),
        "pid": std::process::id(), "event": event,
    });
    if let (Some(o), Value::Object(f)) = (line.as_object_mut(), fields) {
        o.extend(f);
    }
    let _guard = LOG.lock();
    let result = std::fs::create_dir_all(path.parent().unwrap_or(Path::new(".")))
        .and_then(|_| std::fs::OpenOptions::new().create(true).append(true).open(&path))
        .and_then(|mut f| writeln!(f, "{line}").and_then(|_| f.sync_data()));
    if let Err(e) = result {
        eprintln!("recovery log {}: {e}", path.display());
    }
}

/// A copy of `v` without any field whose name suggests a secret, for logging results.
pub fn without_secrets(v: &Value) -> Value {
    match v {
        Value::Object(o) => Value::Object(
            o.iter()
                .filter(|(k, _)| {
                    let k = k.to_ascii_lowercase();
                    !["password", "secret", "recovery_key", "recoverykey", "passphrase", "dek", "kek"].iter().any(|s| k.contains(s))
                })
                .map(|(k, v)| (k.clone(), without_secrets(v)))
                .collect(),
        ),
        Value::Array(a) => Value::Array(a.iter().map(without_secrets).collect()),
        other => other.clone(),
    }
}

/// Facts about this computer for the start of a log: never anything secret.
pub fn session_facts() -> Value {
    let mut v = json!({
        "os_build": os_build(),
        "firmware": firmware(),
        "cpus": std::thread::available_parallelism().map(|n| n.get()).unwrap_or(0),
    });
    if let Some(m) = memory_mb() {
        v["memory_mb"] = json!(m);
    }
    v
}

pub fn os_build() -> String {
    #[cfg(windows)]
    {
        let k = r"SOFTWARE\Microsoft\Windows NT\CurrentVersion";
        let build = sys::string(k, "CurrentBuild").unwrap_or_default();
        let ubr = sys::dword(k, "UBR").map(|u| format!(".{u}")).unwrap_or_default();
        let name = sys::string(k, "ProductName").unwrap_or_default();
        format!("{name} build {build}{ubr}").trim().to_string()
    }
    #[cfg(not(windows))]
    {
        String::new()
    }
}

/// "UEFI" or "BIOS", and whether Secure Boot is on, from the registry WinPE and Windows
/// both keep.
pub fn firmware() -> Value {
    #[cfg(windows)]
    {
        let uefi = sys::dword(r"SYSTEM\CurrentControlSet\Control", "PEFirmwareType").map(|t| if t == 2 { "UEFI" } else { "BIOS" });
        let secure = sys::dword(r"SYSTEM\CurrentControlSet\Control\SecureBoot\State", "UEFISecureBootEnabled");
        json!({"type": uefi, "secure_boot": secure.map(|s| s == 1)})
    }
    #[cfg(not(windows))]
    {
        Value::Null
    }
}

fn memory_mb() -> Option<u64> {
    #[cfg(windows)]
    {
        #[link(name = "kernel32")]
        unsafe extern "system" {
            fn GlobalMemoryStatusEx(b: *mut u8) -> i32;
        }
        // MEMORYSTATUSEX: 64 bytes, its length first; total physical memory at byte 8.
        let mut b = [0u8; 64];
        b[..4].copy_from_slice(&64u32.to_le_bytes());
        // SAFETY: the buffer is 64 bytes with its length set.
        (unsafe { GlobalMemoryStatusEx(b.as_mut_ptr()) } != 0).then(|| u64::from_le_bytes(b[8..16].try_into().unwrap()) >> 20)
    }
    #[cfg(not(windows))]
    {
        None
    }
}

// ================================================================ offline Windows

/// Windows installations on the mounted volumes (other than the running one), found by
/// their registry hive, with what the boot files look like. Reads only.
pub fn offline_windows(roots: &[String]) -> Vec<Value> {
    let running = system_drive();
    roots
        .iter()
        .filter(|r| !r.to_uppercase().starts_with(&running))
        .filter_map(|root| {
            let r = Path::new(root);
            let hive = r.join(r"Windows\System32\config\SYSTEM");
            if !hive.is_file() {
                return None;
            }
            let kernel = r.join(r"Windows\System32\ntoskrnl.exe");
            Some(json!({
                "root": root,
                "has_kernel": kernel.is_file(),
                "efi_boot_files": r.join(r"Windows\Boot\EFI\bootmgfw.efi").is_file(),
                "bios_boot_files": r.join(r"Windows\Boot\PCAT\bootmgr").is_file(),
                "recovery_image": r.join(r"Windows\System32\Recovery\Winre.wim").is_file(),
            }))
        })
        .collect()
}

/// What an EFI system partition holds: the Windows boot manager and its store.
pub fn esp_contents(root: &str) -> Value {
    let r = Path::new(root);
    json!({
        "root": root,
        "windows_boot_manager": r.join(r"EFI\Microsoft\Boot\bootmgfw.efi").is_file(),
        "bcd_store": r.join(r"EFI\Microsoft\Boot\BCD").is_file(),
        "fallback_loader": r.join(r"EFI\Boot\bootx64.efi").is_file(),
    })
}

/// True if this volume root is the Dewako recovery media itself.
pub fn is_recovery_media(root: &str) -> bool {
    Path::new(root).join(MEDIA_MARKER).is_file()
}

/// The partition style to show for a disk. Windows reports a disk with no partition
/// table at all as MBR with signature 0, which reads as if it held an MBR table.
pub fn style_text<'a>(style: &'a str, app_id: &str, partitions: usize) -> &'a str {
    if style == "MBR" && partitions == 0 && app_id.ends_with("|00000000") { "not initialized" } else { style }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_blank_disk_is_not_called_mbr() {
        assert_eq!(style_text("MBR", "|10737418240|00000000", 0), "not initialized");
        assert_eq!(style_text("MBR", "|10737418240|1234ABCD", 0), "MBR");
        assert_eq!(style_text("MBR", "|10737418240|00000000", 1), "MBR");
        assert_eq!(style_text("GPT", "|1|00000000", 0), "GPT");
    }

    #[test]
    fn dates_are_civil() {
        assert_eq!(civil_date(0), "1970-01-01");
        assert_eq!(civil_date(20_430), "2025-12-08");
        assert_eq!(civil_date(11_016), "2000-02-29");
    }

    #[test]
    fn secrets_never_reach_the_log() {
        let v = json!({"archive_id": "ab", "password": "x", "nested": [{"recovery_key": "k", "ok": 1}], "Passphrase": "p"});
        assert_eq!(without_secrets(&v), json!({"archive_id": "ab", "nested": [{"ok": 1}]}));
    }

    #[test]
    fn winpe_refuses_ram_disk_and_unset_folders() {
        let local = Some(PathBuf::from(r"C:\Users\a\AppData\Local"));
        assert!(choose_data_dir(true, None, "X:", local.clone()).unwrap_err().contains("No folder"));
        assert!(choose_data_dir(true, Some(r"x:\logs".into()), "X:", local.clone()).unwrap_err().contains("RAM disk"));
        assert_eq!(choose_data_dir(true, Some(r"D:\DewakoSuite".into()), "X:", None).unwrap(), PathBuf::from(r"D:\DewakoSuite"));
        // Installed Windows keeps the old folder name, so older journals are still found.
        assert_eq!(choose_data_dir(false, None, "C:", local).unwrap(), PathBuf::from(r"C:\Users\a\AppData\Local\Dewako Storage Tool"));
    }
}
