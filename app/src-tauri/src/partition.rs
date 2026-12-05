//! Partition changes through Windows' own storage commands. This module can destroy
//! data, so every request is checked against a freshly read layout before it runs.
use serde::Deserialize;
use serde_json::Value;

const LAYOUT: &str = r#"
$ErrorActionPreference = 'Stop'
[Console]::OutputEncoding = [Text.Encoding]::UTF8
$disks = foreach ($d in Get-Disk | Sort-Object Number) {
  $parts = @(Get-Partition -DiskNumber $d.Number -ErrorAction SilentlyContinue | Sort-Object Offset | ForEach-Object {
    $v = $_ | Get-Volume -ErrorAction SilentlyContinue
    @{ number = $_.PartitionNumber; offset = $_.Offset; size = $_.Size; type = "$($_.Type)"
       letter = "$($_.DriveLetter)".Trim([char]0); label = "$($v.FileSystemLabel)"; fs = "$($v.FileSystem)"; free = $v.SizeRemaining
       locked = [bool]($_.IsBoot -or $_.IsSystem) }
  })
  @{ number = $d.Number; id = "$($d.UniqueId)"; model = "$($d.FriendlyName)".Trim(); size = $d.Size
     style = "$($d.PartitionStyle)"; sector = $d.LogicalSectorSize; system = [bool]($d.IsBoot -or $d.IsSystem); readonly = [bool]$d.IsReadOnly
     largest_free = $d.LargestFreeExtent; partitions = $parts }
}
ConvertTo-Json -InputObject @($disks) -Depth 5 -Compress
"#;

#[derive(Deserialize, Clone, Default)]
pub struct Request {
    action: String,
    disk: u64,
    /// Windows' unique disk id, so a reconnected drive cannot be mistaken for another.
    id: String,
    partition: Option<u64>,
    offset: Option<u64>,
    size_mb: Option<u64>,
    fs: Option<String>,
    label: Option<String>,
    letter: Option<String>,
    style: Option<String>,
    /// "yes" in any case, typed by the user.
    confirm: String,
}

/// Every script rechecks the disk itself, immediately before acting.
pub(crate) const GUARD: &str = r#"
$ErrorActionPreference = 'Stop'
$ProgressPreference = 'SilentlyContinue'
$d = Get-Disk -Number ([int]$env:P_DISK)
if ("$($d.UniqueId)" -ne $env:P_ID) { throw 'The disk changed. Refresh and try again.' }
if ($d.IsBoot -or $d.IsSystem) { throw 'The Windows disk is locked.' }
if ($env:P_PART) {
  $p = Get-Partition -DiskNumber $d.Number -PartitionNumber ([int]$env:P_PART)
  if ("$($p.Offset)" -ne $env:P_OFFSET) { throw 'The partition changed. Refresh and try again.' }
}
"#;

fn filesystem(request: &Request, size_bytes: u64) -> Result<(String, String), String> {
    let fs = request.fs.clone().unwrap_or_default();
    let max_label = match fs.as_str() {
        "NTFS" => 32,
        "exFAT" => 11,
        "FAT32" if size_bytes <= 32 * (1 << 30) => 11,
        "FAT32" => return Err("Windows can only format FAT32 up to 32 GB.".into()),
        _ => return Err("Choose NTFS, exFAT or FAT32.".into()),
    };
    let label = request.label.clone().unwrap_or_default();
    check_label(&label, max_label)?;
    Ok((fs, label))
}

fn check_label(label: &str, max: usize) -> Result<(), String> {
    let allowed = |c: char| c.is_alphanumeric() || " _-".contains(c);
    if label.chars().count() > max || !label.chars().all(allowed) {
        return Err(format!(
            "Use up to {max} letters, numbers, spaces, - or _ for the label."
        ));
    }
    Ok(())
}

type Plan = (&'static str, Vec<(&'static str, String)>);

/// Checks a request and returns the command to run with its environment values.
fn plan(request: &Request, layout: &Value) -> Result<Plan, String> {
    let disk = layout
        .as_array()
        .into_iter()
        .flatten()
        .find(|d| d["number"].as_u64() == Some(request.disk))
        .ok_or("That disk is no longer connected.")?;
    if request.id.is_empty() || disk["id"] != request.id.as_str() {
        return Err("The disk changed. Refresh and try again.".into());
    }
    // The whole disk holding Windows is off limits, not only its system partitions.
    if disk["system"].as_bool() != Some(false) {
        return Err("This disk holds Windows or the boot files, so it is locked.".into());
    }
    if disk["readonly"].as_bool() != Some(false) {
        return Err("This disk is read-only.".into());
    }
    if !request.confirm.trim().eq_ignore_ascii_case("yes") {
        return Err("Type YES to confirm.".into());
    }

    let mut env = vec![
        ("P_DISK", request.disk.to_string()),
        ("P_ID", request.id.clone()),
    ];
    let partitions = disk["partitions"]
        .as_array()
        .ok_or("The partition list could not be read.")?;
    let used: Vec<String> = layout
        .as_array()
        .into_iter()
        .flatten()
        .flat_map(|d| d["partitions"].as_array().into_iter().flatten())
        .filter_map(|p| p["letter"].as_str().map(str::to_ascii_uppercase))
        .collect();
    let free_letter = || -> Result<String, String> {
        let letter = request
            .letter
            .clone()
            .unwrap_or_default()
            .to_ascii_uppercase();
        if letter.len() != 1 || !("D"..="Z").contains(&letter.as_str()) {
            return Err("Choose a drive letter from D to Z.".into());
        }
        if used.contains(&letter) {
            return Err(format!("{letter}: is already in use."));
        }
        Ok(letter)
    };

    // Actions on the disk as a whole.
    match request.action.as_str() {
        "initialize" => {
            if disk["style"] != "RAW" {
                return Err("Only a blank, uninitialised disk can be initialised.".into());
            }
            let style = request.style.clone().unwrap_or_default();
            if style != "GPT" && style != "MBR" {
                return Err("Choose GPT or MBR.".into());
            }
            env.push(("P_STYLE", style));
            return Ok((
                "Initialize-Disk -Number $d.Number -PartitionStyle $env:P_STYLE",
                env,
            ));
        }
        "create" => {
            let free = disk["largest_free"].as_u64().unwrap_or(0);
            let size = match request.size_mb {
                Some(mb) => mb.checked_mul(1 << 20).ok_or("That size is too large.")?,
                None => free,
            };
            if size < 8 << 20 || size > free {
                return Err(format!("Free space available: {} MB.", free >> 20));
            }
            let (fs, label) = filesystem(request, size)?;
            env.push((
                "P_SIZE",
                request
                    .size_mb
                    .map(|_| size.to_string())
                    .unwrap_or_default(),
            ));
            env.push(("P_FS", fs));
            env.push(("P_LABEL", label));
            return Ok((
                "$a = @{ DiskNumber = $d.Number; AssignDriveLetter = $true }\n\
                 if ($env:P_SIZE) { $a.Size = [uint64]$env:P_SIZE } else { $a.UseMaximumSize = $true }\n\
                 New-Partition @a | Format-Volume -FileSystem $env:P_FS -NewFileSystemLabel \"$env:P_LABEL\" -Confirm:$false",
                env,
            ));
        }
        _ => {}
    }

    // Actions on one partition, identified by number and position.
    let partition = partitions
        .iter()
        .find(|p| {
            p["number"].as_u64() == request.partition && p["offset"].as_u64() == request.offset
        })
        .ok_or("The partition changed. Refresh and try again.")?;
    let kind = partition["type"].as_str().unwrap_or("");
    let ordinary = ["Basic", "IFS", "FAT32", "FAT32 XINT13", "XINT13"].contains(&kind);
    if partition["locked"].as_bool() != Some(false) || !ordinary {
        return Err(format!("{kind} partitions are protected."));
    }
    env.push(("P_PART", request.partition.unwrap_or_default().to_string()));
    env.push(("P_OFFSET", request.offset.unwrap_or_default().to_string()));
    let size = partition["size"].as_u64().unwrap_or(0);

    let command = match request.action.as_str() {
        "delete" => "Remove-Partition -InputObject $p -Confirm:$false",
        "format" => {
            let (fs, label) = filesystem(request, size)?;
            env.push(("P_FS", fs));
            env.push(("P_LABEL", label));
            "$p | Format-Volume -FileSystem $env:P_FS -NewFileSystemLabel \"$env:P_LABEL\" -Confirm:$false"
        }
        "letter" => {
            env.push(("P_LETTER", free_letter()?));
            "Set-Partition -InputObject $p -NewDriveLetter $env:P_LETTER"
        }
        "unletter" => {
            let letter = partition["letter"].as_str().unwrap_or("");
            if letter.is_empty() {
                return Err("This partition has no drive letter.".into());
            }
            env.push(("P_LETTER", letter.to_string()));
            "Remove-PartitionAccessPath -InputObject $p -AccessPath \"$($env:P_LETTER):\\\""
        }
        "label" => {
            let label = request.label.clone().unwrap_or_default();
            check_label(&label, if partition["fs"] == "NTFS" { 32 } else { 11 })?;
            env.push(("P_LABEL", label));
            "$p | Get-Volume | Set-Volume -NewFileSystemLabel \"$env:P_LABEL\""
        }
        "resize" => {
            if partition["fs"] != "NTFS" {
                return Err("Only NTFS partitions can be resized.".into());
            }
            let bytes = request
                .size_mb
                .and_then(|mb| mb.checked_mul(1 << 20))
                .ok_or("Enter the new size in MB.")?;
            env.push(("P_SIZE", bytes.to_string()));
            "$s = Get-PartitionSupportedSize -DiskNumber $d.Number -PartitionNumber $p.PartitionNumber\n\
             $n = [uint64]$env:P_SIZE\n\
             if ($n -lt $s.SizeMin -or $n -gt $s.SizeMax) { throw \"Possible size: $([math]::Ceiling($s.SizeMin/1MB)) to $([math]::Floor($s.SizeMax/1MB)) MB.\" }\n\
             Resize-Partition -InputObject $p -Size $n"
        }
        other => return Err(format!("Unknown action: {other}")),
    };
    Ok((command, env))
}

pub(crate) fn powershell(script: &str, env: &[(&str, String)]) -> Result<std::process::Output, String> {
    let root = std::env::var("SystemRoot").unwrap_or_else(|_| r"C:\Windows".into());
    let shell = format!(r"{root}\System32\WindowsPowerShell\v1.0\powershell.exe");
    let mut command = std::process::Command::new(shell);
    command.args(["-NoProfile", "-NonInteractive", "-Command", script]);
    for (name, value) in env {
        command.env(name, value);
    }
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        command.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
    }
    command.output().map_err(|e| e.to_string())
}

#[tauri::command(async)]
pub fn disk_layout() -> Result<Value, String> {
    let out = powershell(LAYOUT, &[])?;
    if !out.status.success() {
        return Err(String::from_utf8_lossy(&out.stderr).into_owned());
    }
    serde_json::from_slice(&out.stdout).map_err(|e| format!("Unreadable disk layout: {e}"))
}

#[tauri::command(async)]
pub fn apply_partition(request: Request) -> Result<(), String> {
    // One change at a time; each is checked against the layout as it is now.
    static BUSY: std::sync::Mutex<()> = std::sync::Mutex::new(());
    let _guard = BUSY
        .try_lock()
        .map_err(|_| "Another change is still running.")?;
    let (command, env) = plan(&request, &disk_layout()?)?;
    // P_PART is cleared unless this request names a partition.
    let mut all = vec![("P_PART", String::new())];
    all.extend(env);
    let out = powershell(&format!("{GUARD}\n{command} | Out-Null"), &all)?;
    if out.status.success() {
        return Ok(());
    }
    let error = String::from_utf8_lossy(&out.stderr);
    let first = error.lines().next().unwrap_or("The change failed.");
    Err(format!(
        "{first} (Partition changes need administrator rights.)"
    ))
}

/// Maintenance on a lettered volume. Neither command removes files: "check" only reads,
/// and "optimize" trims an SSD or defragments a hard disk.
fn tool_script(letter: &str, tool: &str, layout: &Value) -> Result<&'static str, String> {
    let known = letter.len() == 1
        && layout
            .as_array()
            .into_iter()
            .flatten()
            .flat_map(|d| d["partitions"].as_array().into_iter().flatten())
            .any(|p| p["letter"] == letter);
    if !known {
        return Err("That volume is no longer there. Reload the layout.".into());
    }
    match tool {
        "check" => Ok("Repair-Volume -DriveLetter $env:P_LETTER -Scan"),
        "optimize" => Ok("Optimize-Volume -DriveLetter $env:P_LETTER -Verbose 4>&1"),
        other => Err(format!("Unknown tool: {other}")),
    }
}

#[tauri::command(async)]
pub fn partition_tool(letter: String, tool: String) -> Result<String, String> {
    let command = tool_script(&letter, &tool, &disk_layout()?)?;
    let script = format!(
        "$ErrorActionPreference='Stop'; $ProgressPreference='SilentlyContinue'\n{command} | Out-String"
    );
    let out = powershell(&script, &[("P_LETTER", letter)])?;
    if out.status.success() {
        return Ok(String::from_utf8_lossy(&out.stdout).trim().to_string());
    }
    let error = String::from_utf8_lossy(&out.stderr);
    let first = error.lines().next().unwrap_or("It failed.");
    Err(format!("{first} (This needs administrator rights.)"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn layout() -> Value {
        json!([
            {"number": 0, "id": "win", "model": "Windows Disk", "system": true, "readonly": false,
             "style": "GPT", "largest_free": 0, "partitions": [
                {"number": 3, "offset": 100, "size": 1000, "type": "Basic", "letter": "C", "fs": "NTFS", "locked": true}]},
            {"number": 2, "id": "usb", "model": "Test Disk", "system": false, "readonly": false,
             "style": "GPT", "largest_free": 64u64 << 30, "partitions": [
                {"number": 1, "offset": 1048576, "size": 64u64 << 30, "type": "Basic", "letter": "E", "fs": "NTFS", "locked": false},
                {"number": 2, "offset": 999, "size": 1000, "type": "Recovery", "letter": "", "fs": "NTFS", "locked": false}]}
        ])
    }

    fn request(action: &str) -> Request {
        Request {
            action: action.into(),
            disk: 2,
            id: "usb".into(),
            partition: Some(1),
            offset: Some(1048576),
            fs: Some("NTFS".into()),
            confirm: "yes".into(),
            ..Request::default()
        }
    }

    #[test]
    fn a_confirmed_format_is_planned() {
        assert!(plan(&request("format"), &layout()).is_ok());
    }

    #[test]
    fn the_windows_disk_is_always_refused() {
        for action in ["delete", "format", "create", "initialize", "resize"] {
            let mut r = request(action);
            (r.disk, r.id) = (0, "win".into());
            (r.partition, r.offset) = (Some(3), Some(100));
            assert!(
                plan(&r, &layout()).err().unwrap().contains("locked"),
                "{action}"
            );
        }
    }

    #[test]
    fn wrong_confirmation_swapped_disk_and_stale_partition_are_refused() {
        let mut r = request("delete");
        r.confirm = "test".into();
        assert!(plan(&r, &layout()).is_err());
        let mut r = request("delete");
        r.id = "other".into();
        assert!(plan(&r, &layout()).is_err());
        let mut r = request("delete");
        r.offset = Some(5);
        assert!(plan(&r, &layout()).is_err());
    }

    #[test]
    fn maintenance_tools_accept_only_known_volumes_and_tools() {
        assert!(tool_script("E", "check", &layout()).is_ok());
        assert!(tool_script("Z", "check", &layout()).is_err());
        assert!(tool_script("E", "format", &layout()).is_err());
        assert!(tool_script("E; x", "check", &layout()).is_err());
    }

    #[test]
    fn a_letter_can_be_removed_only_with_confirmation() {
        let mut r = request("unletter");
        assert!(plan(&r, &layout()).is_ok());
        r.confirm.clear();
        assert!(plan(&r, &layout()).is_err());
    }

    #[test]
    fn yes_is_accepted_in_any_case_and_nothing_else_is() {
        let mut r = request("delete");
        for (typed, allowed) in [
            ("YES", true),
            (" Yes ", true),
            ("y", false),
            ("Test Disk", false),
        ] {
            r.confirm = typed.into();
            assert_eq!(plan(&r, &layout()).is_ok(), allowed, "{typed}");
        }
    }

    #[test]
    fn protected_partition_types_are_refused() {
        let mut r = request("delete");
        (r.partition, r.offset) = (Some(2), Some(999));
        assert!(plan(&r, &layout()).is_err());
    }

    #[test]
    fn bad_values_are_refused() {
        let mut r = request("format");
        r.fs = Some("FAT32".into()); // 64 GB is too large
        assert!(plan(&r, &layout()).is_err());
        let mut r = request("format");
        r.label = Some("a\";Stop-Computer".into());
        assert!(plan(&r, &layout()).is_err());
        let mut r = request("letter");
        r.letter = Some("C".into());
        assert!(plan(&r, &layout()).is_err());
    }
}
