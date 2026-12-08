//! Volume Shadow Copy snapshots for live backups of NTFS volumes.
//!
//! A snapshot is made through WMI (`Win32_ShadowCopy.Create`, context
//! "ClientAccessible"). That context asks no VSS writers to prepare, so the snapshot is
//! **crash-consistent**: the volume exactly as it was at one instant, like after a
//! power cut. Programs that keep data in memory (databases, mail stores) are not asked
//! to flush it first; application-consistent snapshots need the VSS requester COM
//! interface (IVssBackupComponents), which this app does not implement. The manifest
//! and the screens say "crash-consistent", never more.
//!
//! The snapshot is deleted when the `Shadow` is dropped, also after an error or a
//! cancel. If the app is killed, a ClientAccessible snapshot stays until deleted;
//! `leftovers` lists ones this app made so they can be removed.
use std::process::Command;

pub const CONSISTENCY: &str = "crash-consistent (VSS snapshot, no application writers involved)";

pub struct Shadow {
    pub id: String,
    /// `\\?\GLOBALROOT\Device\HarddiskVolumeShadowCopyN`
    pub device: String,
}

fn powershell(script: &str) -> Result<String, String> {
    use std::os::windows::process::CommandExt;
    let out = Command::new("powershell.exe")
        .args(["-NoProfile", "-NonInteractive", "-ExecutionPolicy", "Bypass", "-Command", script])
        .creation_flags(0x0800_0000) // CREATE_NO_WINDOW
        .output()
        .map_err(|e| format!("PowerShell could not be started: {e}"))?;
    let text = String::from_utf8_lossy(&out.stdout).trim().to_string();
    if !out.status.success() {
        let err = String::from_utf8_lossy(&out.stderr).trim().to_string();
        return Err(if err.is_empty() { text } else { err });
    }
    Ok(text)
}

/// What Win32_ShadowCopy.Create's return codes mean.
fn reason(code: u32) -> &'static str {
    match code {
        1 => "access denied (the app must run as administrator)",
        2 => "invalid argument",
        3 => "the volume was not found",
        4 => "the volume is not supported by the shadow copy service (only NTFS is)",
        5 => "the shadow copy context is not supported",
        6 => "not enough storage for the snapshot",
        7 => "the volume is in use by another shadow copy operation",
        8 => "the maximum number of shadow copies was reached",
        9 => "another shadow copy is being made; try again shortly",
        10 => "the shadow copy provider had an error",
        11 => "the shadow copy provider is not registered",
        12 => "the shadow copy provider vetoed the snapshot",
        13 => "the shadow copy provider is not supported",
        _ => "an unknown error",
    }
}

fn quote(s: &str) -> String {
    format!("'{}'", s.replace('\'', "''"))
}

/// Snapshots a volume given as `\\?\Volume{...}\` or `C:\`.
pub fn create(volume: &str) -> Result<Shadow, String> {
    if !volume.ends_with('\\') || volume.contains(['\r', '\n']) {
        return Err("Not a volume path.".into());
    }
    let script = format!(
        "$ErrorActionPreference='Stop'; \
         $r = Invoke-CimMethod -ClassName Win32_ShadowCopy -MethodName Create -Arguments @{{Volume={}; Context='ClientAccessible'}}; \
         if ($r.ReturnValue -ne 0) {{ 'ERR ' + $r.ReturnValue }} else {{ \
           $s = Get-CimInstance Win32_ShadowCopy | Where-Object ID -eq $r.ShadowID; \
           'OK ' + $s.ID + '|' + $s.DeviceObject }}",
        quote(volume)
    );
    let out = powershell(&script).map_err(|e| format!("The snapshot could not be made: {e}"))?;
    let line = out.lines().last().unwrap_or("");
    if let Some(code) = line.strip_prefix("ERR ") {
        let c = code.trim().parse().unwrap_or(99);
        return Err(format!("The snapshot could not be made: {} (code {c}).", reason(c)));
    }
    let (id, device) = line.strip_prefix("OK ").and_then(|r| r.split_once('|')).ok_or_else(|| format!("Unexpected answer from the shadow copy service: {line}"))?;
    if !device.starts_with(r"\\?\GLOBALROOT\Device\HarddiskVolumeShadowCopy") {
        return Err(format!("Unexpected snapshot device: {device}"));
    }
    Ok(Shadow { id: id.to_string(), device: device.to_string() })
}

pub fn delete(id: &str) -> Result<(), String> {
    if !id.starts_with('{') || !id.ends_with('}') || id.len() != 38 || !id[1..37].chars().all(|c| c.is_ascii_hexdigit() || c == '-') {
        return Err("Not a snapshot id.".into());
    }
    powershell(&format!(
        "$ErrorActionPreference='Stop'; Get-CimInstance Win32_ShadowCopy | Where-Object ID -eq {} | Remove-CimInstance",
        quote(id)
    ))
    .map(|_| ())
}

impl Drop for Shadow {
    fn drop(&mut self) {
        if delete(&self.id).is_err() {
            let _ = delete(&self.id);
        }
    }
}

/// Opens a snapshot (or any volume device) for reading, with its length.
pub fn open_device(path: &str, sector: u64) -> Result<crate::storage::device::Disk, String> {
    use std::os::windows::fs::OpenOptionsExt;
    let file = std::fs::OpenOptions::new()
        .read(true)
        .share_mode(7)
        .open(path.trim_end_matches('\\'))
        .map_err(|e| format!("Could not open {path}: {e}"))?;
    // The last sectors of a volume (NTFS's backup boot sector) lie past the size the
    // file system reports; reading them through a volume handle needs extended access.
    let _ = crate::disks::sys::ioctl(&file, 0x0009_0083, &[], 0); // FSCTL_ALLOW_EXTENDED_DASD_IO
    // IOCTL_DISK_GET_LENGTH_INFO
    let len = crate::disks::sys::ioctl(&file, 0x0007_405C, &[], 8).map_err(|e| format!("Could not read the length of {path}: {e}"))?;
    let length = u64::from_le_bytes(len[..8].try_into().map_err(|_| "short answer")?);
    Ok(crate::storage::device::Disk { file, length, sector })
}
