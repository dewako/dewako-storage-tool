//! Partition changes. Create, delete, format, drive letters and labels go straight to
//! the disk and volume drivers (see `native`); resizing and initialising still use
//! Windows' storage commands. This module can destroy data, so every request is checked
//! against a freshly read layout before it runs.
use serde::Deserialize;
use serde_json::Value;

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
const GUARD: &str = r#"
$ErrorActionPreference = 'Stop'
$ProgressPreference = 'SilentlyContinue'
$d = Get-Disk -Number ([int]$env:P_DISK)
$wid = switch ("$($d.PartitionStyle)") { 'GPT' { "$($d.Guid)" } 'MBR' { "$($d.Signature)" } default { '' } }
if ($wid -ne $env:P_ID -or "$($d.Size)" -ne $env:P_DSIZE) { throw 'The disk changed. Refresh and try again.' }
$win = $env:P_WINDISK -eq '1'
if (($d.IsBoot -or $d.IsSystem) -and -not $win) { throw 'The Windows disk is locked.' }
if ($env:P_PART) {
  $p = Get-Partition -DiskNumber $d.Number -PartitionNumber ([int]$env:P_PART)
  if ("$($p.Offset)" -ne $env:P_OFFSET) { throw 'The partition changed. Refresh and try again.' }
  if ($win -and ($p.IsSystem -or $p.IsActive -or "$($p.Type)" -in 'System','Reserved','Recovery','Unknown')) { throw 'This partition of the Windows disk is locked.' }
  if ($win -and $p.IsBoot -and $env:P_ACTION -notin 'resize','split','label') { throw 'Windows runs from this partition: it cannot be formatted, deleted or given another drive letter.' }
}
"#;

fn filesystem(request: &Request, size_bytes: u64) -> Result<(String, String), String> {
    let fs = request.fs.clone().unwrap_or_default();
    let max_label = match fs.as_str() {
        "NTFS" => 32,
        "exFAT" => 11,
        "FAT32" if size_bytes < 2 << 40 => 11,
        "FAT32" => return Err("FAT32 works only up to 2 TB.".into()),
        _ => return Err("Choose NTFS, exFAT or FAT32.".into()),
    };
    let label = request.label.clone().unwrap_or_default();
    check_label(&label, max_label)?;
    if fs == "FAT32" && !label.is_ascii() {
        return Err("A FAT32 label can use only English letters A-Z, digits, spaces, - or _.".into());
    }
    Ok((fs, label))
}

/// NTFS resizes through Windows' NTFS driver; exFAT, which Windows cannot resize, through
/// this app's own exFAT code, which needs raw access: not on the Windows disk, where only
/// Windows' storage service changes the table. ReFS cannot shrink; Windows' storage
/// service extends it.
fn resizable(partition: &Value, windisk: bool, what: &str) -> Result<(), String> {
    match partition["fs"].as_str() {
        Some("NTFS") => Ok(()),
        Some("exFAT") if !windisk => Ok(()),
        Some("exFAT") => Err(format!("On the Windows disk only NTFS partitions can be {what}.")),
        // ReFS cannot be shrunk; it is grown by Windows itself (see "resize").
        Some("ReFS") if what == "resized" => Ok(()),
        Some("ReFS") => Err("ReFS cannot be shrunk, so no space can be taken from it.".into()),
        _ => Err(format!("Only NTFS and exFAT partitions can be {what}, and ReFS can be extended.")),
    }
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
    if disk["responding"] == false {
        return Err("This disk is not responding.".into());
    }
    if request.id.is_empty() || disk["id"] != request.id.as_str() {
        return Err("The disk changed. Refresh and try again.".into());
    }
    // On the Windows disk, the partition Windows runs from can be resized and relabelled,
    // its System, Reserved and Recovery partitions are locked, and other data partitions
    // and unallocated space can be changed as on any disk. In the recovery environment the
    // "system" disk is the recovery media itself: locked entirely.
    let windisk = disk["system"].as_bool() != Some(false);
    if windisk && crate::environment::is_winpe() {
        return Err("This is the disk the recovery media runs from, so it is locked.".into());
    }
    if windisk && !["create", "format", "delete", "letter", "unletter", "label", "resize", "split"].contains(&request.action.as_str()) {
        return Err("This disk holds Windows, so that is not offered for it.".into());
    }
    if disk["readonly"].as_bool() != Some(false) {
        if disk["offline"] == true && !disk["duplicate_of"].is_null() {
            return Err(offline_reason(disk) + " Allow writing to it first (Disks page) to bring it online.");
        }
        return Err("This disk is read-only.".into());
    }
    if let Some(reason) = disk["managed"].as_str().filter(|r| !r.is_empty()) {
        return Err(reason.into());
    }
    let typed = request.confirm.trim();
    if !typed.eq_ignore_ascii_case("yes") && !typed.eq_ignore_ascii_case("protected") {
        return Err("Type YES to confirm.".into());
    }
    let offline = disk["offline"] == true;
    if offline && !["online", "delete"].contains(&request.action.as_str()) {
        return Err(offline_reason(disk) + " A new or changed partition would not show up. Choose \"Bring the disk online\" first.");
    }

    let mut env = vec![
        ("P_WINDISK", if windisk { "1".into() } else { String::new() }),
        ("P_ACTION", request.action.clone()),
        ("P_DISK", request.disk.to_string()),
        // The disk's GPT GUID or MBR signature and size, as Get-Disk shows them.
        ("P_ID", disk["windows_id"].as_str().unwrap_or("").to_string()),
        ("P_DSIZE", disk["size"].as_u64().unwrap_or(0).to_string()),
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
        "online" => {
            if !offline {
                return Err("This disk is already online.".into());
            }
            // A copy keeps its original's ID: it needs one of its own to come online.
            let new_id = !disk["duplicate_of"].is_null();
            env.push(("P_NEWID", if new_id { "1".into() } else { String::new() }));
            return Ok(("$null = $d", env));
        }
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
            // In the unallocated region chosen, or else in the largest one.
            let free = match request.offset {
                Some(at) => disk["free"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .find(|r| r["offset"].as_u64() == Some(at))
                    .and_then(|r| r["size"].as_u64())
                    .ok_or("That unallocated space changed. Refresh and try again.")?,
                None => disk["largest_free"].as_u64().unwrap_or(0),
            };
            if free < 8 << 20 {
                return Err("There is no unallocated space on this disk. Shrink or delete a partition first, or use \"Create partition here\" on an NTFS or exFAT partition.".into());
            }
            let size = match request.size_mb {
                Some(mb) => mb.checked_mul(1 << 20).ok_or("That size is too large.")?,
                None => free,
            };
            if size < 8 << 20 || size > free {
                return Err(format!("Choose 8 to {} MB: that is the unallocated space there.", free >> 20));
            }
            env.push(("P_LENGTH", size.to_string()));
            env.push(("P_AT", request.offset.map(|o| o.to_string()).unwrap_or_default()));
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
                 if ($env:P_AT) { $a.Offset = [uint64]$env:P_AT; $a.Size = [uint64]$env:P_LENGTH } \
                 elseif ($env:P_SIZE) { $a.Size = [uint64]$env:P_SIZE } else { $a.UseMaximumSize = $true }\n\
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
    let windows = partition["windows"] == true;
    if windisk {
        if !ordinary(kind) || (partition["locked"].as_bool() != Some(false) && !windows) {
            return Err(format!("This {kind} partition of the Windows disk is locked."));
        }
        if windows && !["resize", "split", "label"].contains(&request.action.as_str()) {
            return Err("Windows runs from this partition: only Resize, Create partition here and Change label are allowed.".into());
        }
    } else if partition["locked"].as_bool() != Some(false) {
        return Err(format!("This {kind} partition is in use by Windows, so it is locked."));
    }
    if !ordinary(kind) {
        if !["delete", "format"].contains(&request.action.as_str()) {
            return Err(format!("{kind} partitions are protected: only Delete and Format are offered."));
        }
        if !typed.eq_ignore_ascii_case("protected") {
            return Err(format!("This is a protected {kind} partition. Type PROTECTED to confirm."));
        }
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
            if partition["volume"].as_str().unwrap_or("").is_empty() {
                return Err("This partition has no volume to label.".into());
            }
            env.push(("P_LABEL", label));
            // The guard checks the partition; the label itself is set from Rust.
            "$null = $p"
        }
        "resize" => {
            resizable(partition, windisk, "resized")?;
            let bytes = request
                .size_mb
                .and_then(|mb| mb.checked_mul(1 << 20))
                .ok_or("Enter the new size in MB.")?;
            if bytes < 16 << 20 {
                return Err("The smallest size is 16 MB.".into());
            }
            if partition["fs"] == "ReFS" && bytes <= size {
                return Err("ReFS can only be extended: choose a size larger than it is now.".into());
            }
            env.push(("P_SIZE", bytes.to_string()));
            if partition["fs"] == "ReFS" {
                env.push(("P_REFS", "1".into()));
            }
            // Done from Rust through the disk and NTFS drivers, except on the Windows disk,
            // where Windows' storage service does it.
            "Resize-Partition -InputObject $p -Size ([uint64]$env:P_SIZE)"
        }
        "split" => {
            resizable(partition, windisk, "split to make a new one")?;
            let bytes = request
                .size_mb
                .and_then(|mb| mb.checked_mul(1 << 20))
                .ok_or("Enter the new partition's size in MB.")?;
            if bytes < 8 << 20 || bytes + (16 << 20) > size {
                return Err(format!("Choose 8 to {} MB.", size.saturating_sub(16 << 20) >> 20));
            }
            let (fs, label) = filesystem(request, bytes)?;
            env.push(("P_SIZE", bytes.to_string()));
            env.push(("P_FS", fs));
            env.push(("P_LABEL", label));
            // As for resize: this script runs only on the Windows disk.
            "$new = [uint64]([math]::Floor(($p.Size - [uint64]$env:P_SIZE) / 1MB) * 1MB)\n\
             Resize-Partition -InputObject $p -Size $new\n\
             New-Partition -DiskNumber $d.Number -Offset ($p.Offset + $new) -Size ([uint64]$env:P_SIZE) -AssignDriveLetter | Format-Volume -FileSystem $env:P_FS -NewFileSystemLabel \"$env:P_LABEL\" -Confirm:$false"
        }
        other => return Err(format!("Unknown action: {other}")),
    };
    Ok((command, env))
}

/// Why Windows keeps the disk offline, in plain words.
fn offline_reason(disk: &Value) -> String {
    match disk["duplicate_of"].as_u64() {
        Some(n) => format!("This disk is kept offline because it has the same disk ID as disk {n}."),
        None => "Windows keeps this disk offline.".into(),
    }
}

/// Partition types Windows treats as ordinary data. Anything else is protected.
pub(crate) fn ordinary(kind: &str) -> bool {
    ["Basic", "IFS", "FAT32", "FAT32 XINT13", "XINT13"].contains(&kind)
}

fn powershell(script: &str, env: &[(&str, String)]) -> Result<std::process::Output, String> {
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

/// Read from the drivers, so a stalled drive elsewhere cannot hold the layout up.
#[tauri::command(async)]
pub fn disk_layout() -> Result<Value, String> {
    Ok(crate::disks::layout())
}

/// exFAT resizes that were interrupted, for the banner on the Partitions screen.
#[tauri::command]
pub fn exfat_pending() -> Vec<crate::exfatresize::Undo> {
    crate::native::exfat_pending()
}

/// Puts back what an interrupted exFAT resize changed, from its undo record.
#[tauri::command(async)]
pub fn exfat_rollback(id: String) -> Result<String, String> {
    crate::native::exfat_rollback(&id)
}

/// What the running change is doing, for the screen: {"step", "seconds"}.
#[tauri::command]
pub fn partition_step() -> Option<Value> {
    crate::native::current_step().map(|(step, seconds)| serde_json::json!({"step": step, "seconds": seconds}))
}

#[tauri::command(async)]
pub fn apply_partition(request: Request) -> Result<(), String> {
    let facts = serde_json::json!({ "type": "partition", "action": request.action, "disk": request.disk, "disk_id": request.id, "partition": request.partition, "offset": request.offset });
    crate::environment::log("operation-start", facts.clone());
    crate::native::step(Some("Checking the disk"));
    let result = apply(request);
    crate::native::step(None);
    let mut end = facts;
    end["status"] = serde_json::json!(if result.is_ok() { "finished" } else { "failed" });
    end["error"] = serde_json::json!(result.as_ref().err());
    crate::environment::log("operation-end", end);
    result
}

fn apply(request: Request) -> Result<(), String> {
    // One change at a time; each is checked against the layout as it is now.
    static BUSY: std::sync::Mutex<()> = std::sync::Mutex::new(());
    let _guard = BUSY
        .try_lock()
        .map_err(|_| "Another change is still running.")?;
    #[allow(unused_mut)]
    let mut layout = disk_layout()?;
    // Tests only: treats a virtual disk as the Windows disk, to run its storage-service path.
    #[cfg(test)]
    if let Some(n) = std::env::var("DEWAKO_TEST_AS_WINDOWS_DISK").ok().and_then(|n| n.parse::<u64>().ok()) {
        for d in layout.as_array_mut().into_iter().flatten().filter(|d| d["number"].as_u64() == Some(n)) {
            d["system"] = serde_json::json!(true);
        }
    }
    let (command, env) = plan(&request, &layout)?;
    let value = |name: &str| env.iter().find(|(n, _)| *n == name).map(|(_, v)| v.clone()).unwrap_or_default();
    let disk = layout
        .as_array()
        .into_iter()
        .flatten()
        .find(|d| d["number"].as_u64() == Some(request.disk));
    let part = disk
        .and_then(|d| d["partitions"].as_array())
        .into_iter()
        .flatten()
        .find(|p| p["number"].as_u64() == request.partition && p["offset"].as_u64() == request.offset);
    let text = |p: &Value, name: &str| p[name].as_str().unwrap_or("").to_string();
    if let Some(p) = part {
        if matches!(request.action.as_str(), "resize" | "split") && value("P_WINDISK") != "1" && crate::storage::engine::hibernated(&text(p, "volume")) {
            return Err(crate::storage::planner::HIBERNATED.into());
        }
        // Logs and journals must stay on a volume that is not taken away under them.
        let goes = match request.action.as_str() {
            "format" | "delete" | "letter" | "unletter" => true,
            "resize" | "split" => text(p, "fs") == "exFAT",
            _ => false,
        };
        let home = crate::environment::data_dir()?.to_string_lossy().chars().next().map(String::from).unwrap_or_default();
        if goes && text(p, "letter").eq_ignore_ascii_case(&home) {
            return Err(format!("Logs and journals are kept on {home}: while this runs. Choose a log folder on another partition first."));
        }
    }
    // The Windows disk is changed only through Windows' storage service, below: writing its
    // partition table directly would make Windows take volumes away and back while in use.
    let windisk = value("P_WINDISK") == "1";
    let disk = disk.filter(|_| !windisk);
    if let (Some(d), "online") = (disk, request.action.as_str()) {
        return crate::native::bring_online(request.disk as u32, d["windows_id"].as_str().unwrap_or(""), !value("P_NEWID").is_empty());
    }
    if let (Some(d), "create", Some(at)) = (disk, request.action.as_str(), request.offset) {
        return crate::native::create_at(
            request.disk as u32,
            d["windows_id"].as_str().unwrap_or(""),
            at,
            value("P_LENGTH").parse().unwrap_or(0),
            &value("P_FS"),
            &value("P_LABEL"),
        );
    }
    if let (Some(d), "create") = (disk, request.action.as_str()) {
        let size = request.size_mb.map(|mb| mb << 20);
        return crate::native::create(
            request.disk as u32,
            d["windows_id"].as_str().unwrap_or(""),
            size,
            &value("P_FS"),
            &value("P_LABEL"),
        );
    }
    if let (Some(d), Some(_)) = (disk, part) {
        let target = crate::native::Target {
            disk: request.disk as u32,
            number: request.partition.unwrap_or_default() as u32,
            offset: request.offset.unwrap_or_default(),
            windows_id: d["windows_id"].as_str().unwrap_or("").to_string(),
        };
        match request.action.as_str() {
            "delete" => return crate::native::delete(&target),
            "format" => return crate::native::format(&target, &value("P_FS"), &value("P_LABEL")),
            "letter" => return crate::native::set_letter(&target, &value("P_LETTER")),
            "unletter" => return crate::native::remove_letter(&target, &value("P_LETTER")),
            // ReFS is extended by Windows' storage service, with the script below.
            "resize" if value("P_REFS").is_empty() => return crate::native::resize(&target, value("P_SIZE").parse().unwrap_or(0)),
            "split" => {
                let size = value("P_SIZE").parse().unwrap_or(0);
                return crate::native::split(&target, size, &value("P_FS"), &value("P_LABEL"));
            }
            _ => {}
        }
    }
    if request.action == "label" {
        // Renaming cannot lose data, and plan has just matched the partition against a
        // fresh layout, so this skips Windows' storage commands, which a stalled drive
        // elsewhere can hold up for a minute.
        let volume = layout
            .as_array()
            .into_iter()
            .flatten()
            .filter(|d| d["number"].as_u64() == Some(request.disk))
            .flat_map(|d| d["partitions"].as_array().into_iter().flatten())
            .find(|p| p["number"].as_u64() == request.partition && p["offset"].as_u64() == request.offset)
            .and_then(|p| p["volume"].as_str())
            .ok_or("The partition changed. Refresh and try again.")?;
        return crate::disks::set_label(volume, request.label.as_deref().unwrap_or(""));
    }
    // The storage service takes a disk number, which nothing can hold to one device.
    if crate::environment::is_winpe() {
        return Err("This change goes through Windows' storage service, which cannot be tied to the disk you allowed, so it is not offered in the recovery environment.".into());
    }
    // P_PART is cleared unless this request names a partition.
    let mut all = vec![("P_PART", String::new()), ("P_AT", String::new())];
    all.extend(env);
    let out = powershell(&format!("{GUARD}\n{command} | Out-Null"), &all)?;
    crate::disks::forget(request.disk as u32);
    if out.status.success() {
        return Ok(());
    }
    let error = String::from_utf8_lossy(&out.stderr);
    let first = error.lines().next().unwrap_or("The change failed.");
    Err(first.to_string())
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
        // defrag.exe does what Optimize-Volume does, without first listing every volume.
        "optimize" => Ok(r#"& "$env:SystemRoot\System32\defrag.exe" "$($env:P_LETTER):" /O"#),
        other => Err(format!("Unknown tool: {other}")),
    }
}

/// The file system on the volume with drive `letter`, as the layout reports it.
fn fs_of(letter: &str, layout: &Value) -> String {
    layout
        .as_array()
        .into_iter()
        .flatten()
        .flat_map(|d| d["partitions"].as_array().into_iter().flatten())
        .find(|p| p["letter"] == letter)
        .and_then(|p| p["fs"].as_str())
        .unwrap_or("")
        .to_string()
}

/// What `chkdsk`'s read-only scan found, without its progress lines: Repair-Volume scans
/// only NTFS and ReFS, so exFAT and FAT are checked this way.
fn chkdsk_summary(letter: &str, code: Option<i32>, output: &str) -> String {
    let lines: Vec<&str> = output
        .split(['\r', '\n'])
        .map(str::trim)
        .filter(|l| !l.is_empty() && !l.contains("percent completed") && !l.to_lowercase().contains("shadow cop"))
        // Progress, timings, and what chkdsk misses in WinPE (no event log, no COM classes).
        .filter(|l| !["Progress:", "Phase duration", "Total duration", "Class not registered", "Unable to obtain a handle to the event log"].iter().any(|n| l.starts_with(n)))
        .collect();
    let verdict = match code {
        Some(0) => "No problems were found.".to_string(),
        Some(c) => format!(
            "chkdsk found problems (exit code {c}). Nothing was changed. Back up anything important first. To repair them, run \"chkdsk {letter}: /f\" as administrator in an installed Windows, with every file on the drive closed. The recovery environment does not repair, and may show the drive under another letter."
        ),
        None => "chkdsk stopped without a result.".to_string(),
    };
    format!("{verdict}\n\n{}", lines.join("\n"))
}

/// Runs chkdsk on a lettered volume: read-only, or with `repair` to fix what it finds.
/// For the recovery environment, where Windows' storage cmdlets are not needed for it.
/// A repair is refused in the recovery environment, before anything is looked at.
/// A volume on the recovery media, or with a hibernated Windows on it, is not repaired.
pub fn check_volume(letter: &str, repair: bool) -> Result<String, String> {
    if repair {
        crate::protect::repair_offered(crate::environment::is_winpe())?;
    }
    // Tests only: stops here, so the refusal test cannot reach a disk or chkdsk.
    #[cfg(test)]
    if std::env::var_os("DEWAKO_TEST_STOP_BEFORE_DISKS").is_some() {
        return Err("Stopped before the disk layout.".into());
    }
    let layout = disk_layout()?;
    let (disk, part) = layout
        .as_array()
        .into_iter()
        .flatten()
        .find_map(|d| d["partitions"].as_array().into_iter().flatten().find(|p| !letter.is_empty() && p["letter"] == letter).map(|p| (d, p)))
        .ok_or("That volume is no longer there. Refresh the disks.")?;
    if repair {
        crate::environment::data_dir()?;
        if disk["system"] != false || disk["readonly"] != false {
            return Err("This disk is protected, so nothing on it is repaired.".into());
        }
        crate::disks::authorize_path(&format!(r"{letter}:\"))?;
        if crate::storage::engine::hibernated(part["volume"].as_str().unwrap_or("")) {
            return Err(crate::storage::planner::HIBERNATED.into());
        }
    }
    let root = std::env::var("SystemRoot").unwrap_or_else(|_| r"C:\Windows".into());
    let mut command = std::process::Command::new(format!(r"{root}\System32\chkdsk.exe"));
    command.arg(format!("{letter}:")).stdin(std::process::Stdio::null());
    if repair {
        command.args(["/f", "/x"]);
    }
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        command.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
    }
    let out = command.output().map_err(|e| format!("Could not run chkdsk: {e}"))?;
    let text = String::from_utf8_lossy(&out.stdout);
    if !repair {
        return Ok(chkdsk_summary(letter, out.status.code(), &text));
    }
    let lines = chkdsk_summary(letter, Some(0), &text);
    let lines = lines.split_once("\n\n").map_or("", |x| x.1);
    // 0: nothing wrong; 1: errors found and fixed; 2: cleanup only; 3: could not finish.
    match out.status.code() {
        Some(0) => Ok(format!("No problems were found.\n\n{lines}")),
        Some(1 | 2) => Ok(format!("Problems were found and repaired.\n\n{lines}")),
        code => Err(format!("chkdsk could not repair {letter}: (exit code {}).\n\n{lines}", code.map_or("none".into(), |c| c.to_string()))),
    }
}

#[tauri::command(async)]
pub fn partition_tool(letter: String, tool: String) -> Result<String, String> {
    let layout = disk_layout()?;
    let command = tool_script(&letter, &tool, &layout)?;
    if tool != "check" && crate::environment::is_winpe() {
        return Err("That tool is not offered in the recovery environment.".into());
    }
    if tool == "check" && !["NTFS", "ReFS"].contains(&fs_of(&letter, &layout).as_str()) {
        let mut command = std::process::Command::new("chkdsk.exe");
        command.arg(format!("{letter}:"));
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            command.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
        }
        let out = command
            .output()
            .map_err(|e| format!("Could not run chkdsk: {e}"))?;
        return Ok(chkdsk_summary(&letter, out.status.code(), &String::from_utf8_lossy(&out.stdout)));
    }
    let script = format!(
        "$ErrorActionPreference='Stop'; $ProgressPreference='SilentlyContinue'\n{command} | Out-String"
    );
    let out = powershell(&script, &[("P_LETTER", letter)])?;
    if out.status.success() {
        return Ok(String::from_utf8_lossy(&out.stdout).trim().to_string());
    }
    let error = String::from_utf8_lossy(&out.stderr);
    let first = error.lines().next().unwrap_or("It failed.");
    Err(first.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn layout() -> Value {
        json!([
            {"number": 0, "id": "win", "model": "Windows Disk", "system": true, "readonly": false,
             "style": "GPT", "largest_free": 0, "partitions": [
                {"number": 1, "offset": 10, "size": 50, "type": "System", "letter": "", "fs": "FAT32", "locked": true},
                {"number": 2, "offset": 60, "size": 16, "type": "Reserved", "letter": "", "fs": "", "locked": false},
                {"number": 3, "offset": 100, "size": 64u64 << 30, "type": "Basic", "letter": "C", "fs": "NTFS", "volume": "vol-c", "locked": true, "windows": true},
                {"number": 4, "offset": 2000, "size": 500, "type": "Recovery", "letter": "", "fs": "NTFS", "locked": false},
                {"number": 5, "offset": 3000, "size": 64u64 << 30, "type": "Basic", "letter": "D", "fs": "NTFS", "volume": "vol-d", "locked": false}]},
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

    /// Runs every change on a real spare or virtual disk, through the same path as the
    /// app. Run elevated with DEWAKO_PART_DISK set to the disk number:
    /// `cargo test real_partition_changes -- --ignored --nocapture`.
    #[test]
    #[ignore]
    fn real_partition_changes() {
        require_automount();
        let number: u64 = crate::disks::test_disk("DEWAKO_PART_DISK");
        let disk = || {
            disk_layout().unwrap().as_array().unwrap().iter()
                .find(|d| d["number"].as_u64() == Some(number)).unwrap().clone()
        };
        let ours = |d: &Value| {
            d["partitions"].as_array().unwrap().iter()
                .find(|p| p["type"] == "Basic" || p["type"] == "IFS").cloned()
        };
        let run = |action: &str, edit: &dyn Fn(&mut Request), done: &dyn Fn(&Option<Value>) -> bool| {
            let d = disk();
            let mut r = Request { action: action.into(), disk: number, id: d["id"].as_str().unwrap().into(),
                confirm: "yes".into(), ..Request::default() };
            if let Some(p) = ours(&d) {
                (r.partition, r.offset) = (p["number"].as_u64(), p["offset"].as_u64());
            }
            edit(&mut r);
            let started = std::time::Instant::now();
            let result = apply_partition(r);
            println!("{action:<8} {:>5.1}s {result:?}", started.elapsed().as_secs_f64());
            result.unwrap();
            let after = settled(|| ours(&disk()), done);
            println!("         now: {}", after.as_ref().map_or("no partition".into(), |p| p.to_string()));
            after
        };
        // Start from an empty disk.
        while let Some(p) = disk()["partitions"].as_array().unwrap().first().cloned() {
            let d = disk();
            apply_partition(Request { action: "delete".into(), disk: number, id: d["id"].as_str().unwrap().into(),
                partition: p["number"].as_u64(), offset: p["offset"].as_u64(), confirm: "protected".into(),
                ..Request::default() }).unwrap();
        }
        let is = |p: &Option<Value>, key: &str, value: &str| p.as_ref().is_some_and(|p| p[key] == value);
        let made = run("create", &|r| (r.size_mb, r.fs, r.label) = (Some(100), Some("NTFS".into()), Some("Made".into())),
            &|p| is(p, "fs", "NTFS") && is(p, "label", "Made")).unwrap();
        assert_eq!((made["fs"].as_str(), made["label"].as_str()), (Some("NTFS"), Some("Made")));
        let named = run("label", &|r| r.label = Some("Renamed".into()), &|p| is(p, "label", "Renamed")).unwrap();
        assert_eq!(named["label"], "Renamed");
        let used: Vec<String> = disk_layout().unwrap().as_array().unwrap().iter()
            .flat_map(|d| d["partitions"].as_array().unwrap().clone())
            .filter_map(|p| p["letter"].as_str().map(String::from)).collect();
        let free = ('M'..='Y').map(String::from).find(|l| !used.contains(l)).unwrap();
        let lettered = run("letter", &|r| r.letter = Some(free.clone()), &|p| is(p, "letter", &free)).unwrap();
        assert_eq!(lettered["letter"].as_str(), Some(free.as_str()));
        let unlettered = run("unletter", &|_| {}, &|p| is(p, "letter", "")).unwrap();
        assert_eq!(unlettered["letter"], "");
        let formatted = run("format", &|r| (r.fs, r.label) = (Some("exFAT".into()), Some("Fresh".into())),
            &|p| is(p, "fs", "exFAT") && is(p, "label", "Fresh")).unwrap();
        assert_eq!((formatted["fs"].as_str(), formatted["label"].as_str()), (Some("exFAT"), Some("Fresh")));
        assert!(run("delete", &|_| {}, &|p| p.is_none()).is_none());
    }

    /// An exact copy of a virtual disk, attached next to its original, so Windows keeps
    /// it offline: Create is refused until "online" gives it a new ID; then its NTFS
    /// partition mounts with a letter and new partitions go in the unallocated regions
    /// chosen. Run elevated, DEWAKO_PART_DISK = the copy, DEWAKO_TWIN = the original:
    /// `cargo test real_offline_copy -- --ignored --nocapture`.
    #[test]
    #[ignore]
    fn real_offline_copy() {
        let number: u64 = crate::disks::test_disk("DEWAKO_PART_DISK");
        let twin: u64 = crate::disks::test_disk("DEWAKO_TWIN");
        let disk = || disk_layout().unwrap().as_array().unwrap().iter().find(|d| d["number"].as_u64() == Some(number)).unwrap().clone();
        let run = |action: &str, edit: &dyn Fn(&mut Request)| {
            let mut r = Request { action: action.into(), disk: number, id: disk()["id"].as_str().unwrap().into(), confirm: "yes".into(), ..Request::default() };
            edit(&mut r);
            let started = std::time::Instant::now();
            let result = apply_partition(r);
            println!("{action:<7} {:>5.1}s {result:?}", started.elapsed().as_secs_f64());
            result
        };
        let lettered = |offset: u64| {
            for _ in 0..120 {
                if let Some(p) = disk()["partitions"].as_array().unwrap().iter()
                    .find(|p| p["offset"].as_u64() == Some(offset) && p["letter"] != "" && p["fs"] != "") {
                    return p.clone();
                }
                std::thread::sleep(std::time::Duration::from_millis(500));
            }
            panic!("partition at {offset} never mounted with a letter: {}", disk()["partitions"]);
        };
        let d = disk();
        println!("before: offline={} duplicate_of={} free={}", d["offline"], d["duplicate_of"], d["free"]);
        assert_eq!((d["offline"].as_bool(), d["duplicate_of"].as_u64()), (Some(true), Some(twin)));
        let err = run("create", &|r| r.fs = Some("NTFS".into())).unwrap_err();
        assert!(err.contains(&format!("same disk ID as disk {twin}")), "{err}");
        let old = d["windows_id"].clone();
        run("online", &|_| {}).unwrap();
        let d = disk();
        println!("after:  offline={} duplicate_of={} id {} -> {}", d["offline"], d["duplicate_of"], old, d["windows_id"]);
        assert_eq!((d["offline"].as_bool(), d["duplicate_of"].as_u64()), (Some(false), None));
        assert_ne!(d["windows_id"], old);
        let kept = d["partitions"].as_array().unwrap().iter().find(|p| ordinary(p["type"].as_str().unwrap())).unwrap().clone();
        let p = lettered(kept["offset"].as_u64().unwrap());
        println!("        kept partition mounted: {}: {} {:?}", p["letter"], p["fs"], p["label"]);
        assert_eq!((p["fs"].as_str(), p["label"].as_str()), (Some("NTFS"), Some("Original")));
        assert!(std::path::Path::new(&format!(r"{}:\kept.txt", p["letter"].as_str().unwrap())).exists(), "its files stay");
        // Two regions: create in the second, then in what is left of the first.
        let regions = disk()["free"].as_array().unwrap().clone();
        println!("        free: {}", Value::Array(regions.clone()));
        let last = regions.last().unwrap()["offset"].as_u64().unwrap();
        run("create", &|r| (r.offset, r.size_mb, r.fs, r.label) = (Some(last), Some(64), Some("exFAT".into()), Some("Second".into()))).unwrap();
        let p = lettered(last);
        assert_eq!((p["fs"].as_str(), p["label"].as_str(), p["size"].as_u64()), (Some("exFAT"), Some("Second"), Some(64 << 20)));
        let first = regions[0]["offset"].as_u64().unwrap();
        run("create", &|r| (r.offset, r.size_mb, r.fs, r.label) = (Some(first), None, Some("NTFS".into()), Some("Third".into()))).unwrap();
        let p = lettered(first);
        assert_eq!((p["fs"].as_str(), p["label"].as_str(), p["size"].as_u64()), (Some("NTFS"), Some("Third"), regions[0]["size"].as_u64()));
        println!("        end: free={} parts={}", disk()["free"], disk()["partitions"].as_array().unwrap().len());
    }

    /// The Windows disk's path, through Windows' storage service, on a spare virtual disk
    /// treated as the Windows disk: create in a chosen region, shrink, split, label, letter,
    /// format and delete a data partition. Run elevated, DEWAKO_PART_DISK set:
    /// `cargo test real_windows_disk_path -- --ignored --nocapture --test-threads 1`.
    #[test]
    #[ignore]
    fn real_windows_disk_path() {
        let number: u64 = crate::disks::test_disk("DEWAKO_PART_DISK");
        unsafe { std::env::set_var("DEWAKO_TEST_AS_WINDOWS_DISK", number.to_string()) };
        let disk = || disk_layout().unwrap().as_array().unwrap().iter().find(|d| d["number"].as_u64() == Some(number)).unwrap().clone();
        let parts = || disk()["partitions"].as_array().unwrap().iter().filter(|p| ordinary(p["type"].as_str().unwrap())).cloned().collect::<Vec<_>>();
        let run = |action: &str, part: Option<&Value>, edit: &dyn Fn(&mut Request)| {
            let mut r = Request { action: action.into(), disk: number, id: disk()["id"].as_str().unwrap().into(),
                partition: part.and_then(|p| p["number"].as_u64()), offset: part.and_then(|p| p["offset"].as_u64()),
                confirm: "yes".into(), ..Request::default() };
            edit(&mut r);
            let started = std::time::Instant::now();
            let result = apply_partition(r);
            println!("{action:<8} {:>5.1}s {result:?}", started.elapsed().as_secs_f64());
            result.unwrap();
        };
        let mounted = |offset: u64| {
            for _ in 0..120 {
                if let Some(p) = parts().into_iter().find(|p| p["offset"].as_u64() == Some(offset) && p["letter"] != "" && p["fs"] != "") {
                    return p;
                }
                std::thread::sleep(std::time::Duration::from_millis(500));
            }
            panic!("partition at {offset} never mounted with a letter: {}", disk()["partitions"]);
        };
        let region = disk()["free"][0].clone();
        println!("free: {}", disk()["free"]);
        let at = region["offset"].as_u64().unwrap();
        run("create", None, &|r| (r.offset, r.size_mb, r.fs, r.label) = (Some(at), Some(400), Some("NTFS".into()), Some("WinPath".into())));
        let p = mounted(at);
        assert_eq!((p["fs"].as_str(), p["label"].as_str(), p["size"].as_u64()), (Some("NTFS"), Some("WinPath"), Some(400 << 20)));
        run("resize", Some(&p), &|r| r.size_mb = Some(300));
        let p = mounted(at);
        assert_eq!(p["size"].as_u64(), Some(300 << 20));
        run("split", Some(&p), &|r| (r.size_mb, r.fs, r.label) = (Some(100), Some("NTFS".into()), Some("Split".into())));
        let p = mounted(at);
        assert_eq!(p["size"].as_u64(), Some(200 << 20));
        let new = mounted(at + (200 << 20));
        assert_eq!((new["label"].as_str(), new["size"].as_u64()), (Some("Split"), Some(100 << 20)));
        run("label", Some(&p), &|r| r.label = Some("Relabel".into()));
        assert_eq!(mounted(at)["label"], "Relabel");
        run("format", Some(&new), &|r| (r.fs, r.label) = (Some("exFAT".into()), Some("Fmt".into())));
        let new = mounted(at + (200 << 20));
        assert_eq!((new["fs"].as_str(), new["label"].as_str()), (Some("exFAT"), Some("Fmt")));
        run("delete", Some(&new), &|_| {});
        run("delete", Some(&mounted(at)), &|_| {});
        assert!(parts().iter().all(|p| p["offset"].as_u64() != Some(at)));
        unsafe { std::env::remove_var("DEWAKO_TEST_AS_WINDOWS_DISK") };
    }

    #[test]
    fn create_goes_in_the_unallocated_region_chosen_and_no_bigger() {
        let mut l = layout();
        l[1]["free"] = json!([{"offset": 1u64 << 30, "size": 100u64 << 20}, {"offset": 2u64 << 30, "size": 300u64 << 20}]);
        l[1]["largest_free"] = json!(300u64 << 20);
        let mut r = request("create");
        (r.partition, r.offset, r.size_mb) = (None, Some(1 << 30), None);
        let (_, env) = plan(&r, &l).unwrap();
        assert!(env.contains(&("P_LENGTH", (100u64 << 20).to_string())), "the whole region by default");
        r.size_mb = Some(101);
        assert!(plan(&r, &l).unwrap_err().contains("8 to 100 MB"));
        r.size_mb = Some(50);
        assert!(env_of(&r, &l).contains(&("P_LENGTH", (50u64 << 20).to_string())));
        r.offset = Some(5 << 30);
        assert!(plan(&r, &l).unwrap_err().contains("changed"), "a region that is not there");
        // No offset: the largest region, as before.
        r.offset = None;
        r.size_mb = Some(200);
        assert!(plan(&r, &l).is_ok());
        // A full disk says how to make room.
        l[1]["free"] = json!([]);
        l[1]["largest_free"] = json!(0);
        assert!(plan(&r, &l).unwrap_err().contains("no unallocated space"));
    }

    fn env_of(r: &Request, l: &Value) -> Vec<(&'static str, String)> {
        plan(r, l).unwrap().1
    }

    #[test]
    fn an_offline_copy_is_brought_online_with_a_new_id_before_anything_else() {
        let mut l = layout();
        l[1]["offline"] = json!(true);
        l[1]["duplicate_of"] = json!(0);
        let mut r = request("create");
        (r.partition, r.offset) = (None, None);
        let err = plan(&r, &l).unwrap_err();
        assert!(err.contains("same disk ID as disk 0") && err.contains("Bring the disk online"), "{err}");
        assert!(plan(&request("format"), &l).is_err());
        assert!(plan(&request("delete"), &l).is_ok(), "deleting needs no volume");
        let online = request("online");
        assert!(env_of(&online, &l).contains(&("P_NEWID", "1".into())));
        // Offline for another reason: online without touching the ID.
        l[1]["duplicate_of"] = Value::Null;
        assert!(env_of(&online, &l).contains(&("P_NEWID", String::new())));
        l[1]["offline"] = json!(false);
        assert!(plan(&online, &l).unwrap_err().contains("already online"));
        // Not offered on the Windows disk.
        let mut r = request("online");
        (r.disk, r.id) = (0, "win".into());
        assert!(plan(&r, &l).unwrap_err().contains("not offered"));
    }

    #[test]
    fn refs_is_only_extended_and_by_windows() {
        let mut l = layout();
        l[1]["partitions"][0]["fs"] = json!("ReFS");
        let mut grow = request("resize");
        grow.size_mb = Some(70_000);
        assert!(env_of(&grow, &l).contains(&("P_REFS", "1".into())));
        let mut shrink = request("resize");
        shrink.size_mb = Some(1_000);
        assert!(plan(&shrink, &l).unwrap_err().contains("only be extended"));
        let mut split = request("split");
        split.size_mb = Some(1_000);
        assert!(plan(&split, &l).unwrap_err().contains("cannot be shrunk"));
        l[1]["partitions"][0]["fs"] = json!("NTFS");
        assert!(!env_of(&grow, &l).iter().any(|(n, _)| *n == "P_REFS"));
    }

    #[test]
    fn dynamic_disks_and_storage_spaces_members_are_only_read() {
        let mut l = layout();
        l[1]["managed"] = json!(crate::disks::managed_by(&["Basic data", "Dynamic disk data (LDM)"]));
        for action in ["create", "format", "delete", "resize", "label"] {
            assert!(plan(&request(action), &l).unwrap_err().contains("dynamic disk"), "{action}");
        }
        l[1]["managed"] = json!(crate::disks::managed_by(&["Storage Spaces member"]));
        assert!(plan(&request("format"), &l).unwrap_err().contains("Storage Spaces"));
        l[1]["managed"] = json!(crate::disks::managed_by(&["Basic data", "EFI system"]));
        assert!(plan(&request("format"), &l).is_ok());
    }

    #[test]
    fn a_confirmed_format_is_planned() {
        assert!(plan(&request("format"), &layout()).is_ok());
    }

    #[test]
    fn on_the_windows_disk_only_the_windows_partition_and_its_boot_partitions_are_held_back() {
        let on = |number: u64, offset: u64, action: &str| {
            let mut r = request(action);
            (r.disk, r.id, r.partition, r.offset) = (0, "win".into(), Some(number), Some(offset));
            (r.size_mb, r.label, r.letter) = (Some(100), Some("Win".into()), Some("Q".into()));
            r
        };
        let l = layout();
        // C: can be resized, split and relabelled, through Windows' storage service.
        for action in ["resize", "split", "label"] {
            let (command, env) = plan(&on(3, 100, action), &l).unwrap_or_else(|e| panic!("{action}: {e}"));
            assert!(env.contains(&("P_WINDISK", "1".into())), "{action}");
            assert!(!command.starts_with("$null") || action == "label", "{action} runs a storage command");
        }
        for action in ["format", "delete", "letter", "unletter"] {
            assert!(plan(&on(3, 100, action), &l).unwrap_err().contains("Windows runs from this partition"), "{action}");
        }
        // System, Reserved and Recovery are locked for everything, whatever is typed.
        for (number, offset) in [(1, 10), (2, 60), (4, 2000)] {
            for action in ["format", "delete", "letter", "label", "resize", "split"] {
                let mut r = on(number, offset, action);
                r.confirm = "protected".into();
                assert!(plan(&r, &l).unwrap_err().contains("of the Windows disk is locked"), "{number} {action}");
            }
        }
        // Another data partition on it: everything.
        for action in ["format", "delete", "letter", "label", "resize", "split"] {
            assert!(plan(&on(5, 3000, action), &l).is_ok(), "{action}");
        }
        // Unallocated space on it can take a new partition; whole-disk changes are refused.
        let mut l = layout();
        l[0]["free"] = json!([{"offset": 9000, "size": 64u64 << 20}]);
        l[0]["largest_free"] = json!(64u64 << 20);
        let mut r = on(0, 9000, "create");
        (r.partition, r.size_mb) = (None, None);
        assert!(plan(&r, &l).is_ok());
        r.action = "initialize".into();
        assert!(plan(&r, &l).unwrap_err().contains("not offered"));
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
        assert_eq!(fs_of("E", &layout()), "NTFS");
    }

    /// The Check tool on a real volume, read-only: DEWAKO_CHECK_LETTER=E.
    #[test]
    #[ignore]
    fn real_check() {
        let letter = std::env::var("DEWAKO_CHECK_LETTER").expect("DEWAKO_CHECK_LETTER");
        println!("{}", partition_tool(letter, "check".into()).unwrap());
    }

    #[test]
    fn chkdsk_output_is_summarised_without_progress() {
        let out = "The type of the file system is exFAT.\r\n0 percent completed.\r50 percent completed.\r\nWindows has scanned the file system and found no problems.\r\n";
        let clean = chkdsk_summary("D", Some(0), out);
        assert!(clean.starts_with("No problems were found."));
        assert!(clean.contains("found no problems") && !clean.contains("percent"));
        let bad = chkdsk_summary("D", Some(3), out);
        assert!(bad.contains("chkdsk D: /f") && bad.contains("Nothing was changed"));
    }

    #[test]
    fn a_repair_is_refused_in_winpe_before_any_disk_is_looked_at() {
        const NAME: &str = "partition::tests::a_repair_is_refused_in_winpe_before_any_disk_is_looked_at";
        if std::env::var_os("DEWAKO_TEST_STOP_BEFORE_DISKS").is_some() {
            // The child. No letter matches no partition, so chkdsk is not started either way.
            assert_eq!(
                check_volume("", true).unwrap_err(),
                "Repairing a file system with chkdsk is not done in the recovery environment: it cannot be tied to the disk you allowed. Copy off anything important first, then repair the volume in an installed Windows."
            );
            return;
        }
        // A process of its own: the other tests share this one and are not in WinPE.
        let child = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", NAME])
            .env("DEWAKO_WINPE", "1")
            .env("DEWAKO_TEST_STOP_BEFORE_DISKS", "1")
            .output()
            .unwrap();
        let said = String::from_utf8_lossy(&child.stdout);
        assert!(child.status.success() && said.contains("test result: ok. 1 passed;"), "{said}");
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

    /// Windows shows a new, reformatted or relettered volume a moment after the change
    /// returns: read until `ok`, or give up after a minute and let the assert report.
    fn settled<T>(read: impl Fn() -> T, ok: impl Fn(&T) -> bool) -> T {
        let started = std::time::Instant::now();
        loop {
            let value = read();
            if ok(&value) || started.elapsed().as_secs() >= 60 {
                return value;
            }
            std::thread::sleep(std::time::Duration::from_millis(500));
        }
    }

    /// With automatic mounting off a new volume never appears, however long one waits.
    fn require_automount() {
        let out = std::process::Command::new("reg")
            .args(["query", r"HKLM\SYSTEM\CurrentControlSet\Services\mountmgr", "/v", "NoAutoMount"])
            .output().unwrap();
        assert!(!String::from_utf8_lossy(&out.stdout).contains("0x1"),
            "Automatic mounting is off (mountvol /N), so new volumes never appear. Run this in a VM with it on (mountvol /E).");
    }

    /// An EFI, a reserved, a data and a recovery partition, in that order, on an empty disk.
    fn make_protected_layout(number: u64) {
        let script = std::env::temp_dir().join("dewako-test-layout.txt");
        std::fs::write(&script, format!("select disk {number}\r\n\
            create partition efi size=100\r\nformat quick fs=fat32\r\n\
            create partition primary size=300\r\nformat quick fs=ntfs\r\n\
            create partition primary size=300\r\nformat quick fs=ntfs\r\n\
            set id=de94bba4-06d1-4d40-a16a-bfd50179d6ac\r\n")).unwrap();
        let out = std::process::Command::new("diskpart").arg("/s").arg(&script).output().unwrap();
        assert!(out.status.success(), "diskpart: {}", String::from_utf8_lossy(&out.stdout));
    }

    /// Delete, format and letters on protected and ordinary partitions of a spare or
    /// virtual disk, timed. An empty GPT disk (1 GB or more) gets the partitions it
    /// needs. Run elevated, with automatic mounting on, DEWAKO_PART_DISK set:
    /// `cargo test real_native_changes -- --ignored --nocapture --test-threads 1`.
    #[test]
    #[ignore]
    fn real_native_changes() {
        require_automount();
        let number: u64 = crate::disks::test_disk("DEWAKO_PART_DISK");
        let disk = || {
            disk_layout().unwrap().as_array().unwrap().iter()
                .find(|d| d["number"].as_u64() == Some(number)).unwrap().clone()
        };
        let parts = || disk()["partitions"].as_array().unwrap().clone();
        let show = || for p in parts() {
            println!("    #{} {:>4} MB {:<9} {:>2} {:<6} {}", p["number"], p["size"].as_u64().unwrap() >> 20,
                p["type"].as_str().unwrap(), p["letter"].as_str().unwrap(), p["fs"].as_str().unwrap(), p["label"].as_str().unwrap());
        };
        let run = |action: &str, kind: &str, confirm: &str, edit: &dyn Fn(&mut Request)| {
            let d = disk();
            let p = parts().into_iter().find(|p| p["type"] == kind).unwrap_or_else(|| panic!("no {kind}"));
            let mut r = Request { action: action.into(), disk: number, id: d["id"].as_str().unwrap().into(),
                partition: p["number"].as_u64(), offset: p["offset"].as_u64(), confirm: confirm.into(), ..Request::default() };
            edit(&mut r);
            let started = std::time::Instant::now();
            let result = apply_partition(r);
            println!("{action:<8} {kind:<9} {:>5.1}s {result:?}", started.elapsed().as_secs_f64());
            result
        };
        if parts().iter().all(|p| p["type"] == "Reserved") {
            make_protected_layout(number);
        }
        let parts_have = |kind: &str| parts().iter().any(|p| p["type"] == kind);
        assert!(settled(|| ["System", "Basic", "Recovery"].iter().all(|k| parts_have(k)), |all| *all),
            "needs a System, a data and a Recovery partition, or an empty disk");
        show();
        assert!(run("delete", "Recovery", "yes", &|_| {}).unwrap_err().contains("PROTECTED"));
        run("format", "Basic", "yes", &|r| (r.fs, r.label) = (Some("NTFS".into()), Some("Data".into()))).unwrap();
        let free = ('M'..='Y').map(String::from).find(|l| !std::path::Path::new(&format!("{l}:\\")).exists()).unwrap();
        run("letter", "Basic", "yes", &|r| r.letter = Some(free.clone())).unwrap();
        assert!(settled(|| parts().iter().any(|p| p["letter"] == free.as_str() && p["fs"] == "NTFS" && p["label"] == "Data"), |found| *found));
        show();
        run("unletter", "Basic", "yes", &|r| r.letter = Some(free.clone())).unwrap();
        run("format", "Recovery", "PROTECTED", &|r| (r.fs, r.label) = (Some("exFAT".into()), Some("Was_Rec".into()))).unwrap();
        assert!(settled(|| parts().iter().any(|p| p["type"] == "Basic" && p["fs"] == "exFAT" && p["label"] == "Was_Rec"), |found| *found));
        show();
        run("delete", "System", "protected", &|_| {}).unwrap();
        while parts().iter().any(|p| p["type"] == "Reserved") {
            run("delete", "Reserved", "protected", &|_| {}).unwrap();
        }
        run("delete", "Basic", "yes", &|_| {}).unwrap();
        show();
        assert_eq!(parts().len(), 1, "only the formatted recovery partition is left");
    }

    /// exFAT and FAT32 written by this app, on an empty spare or virtual disk: each is
    /// created or formatted, then Windows' chkdsk must find no problems and a file must
    /// survive a write and read. Run elevated with DEWAKO_PART_DISK set:
    /// `cargo test real_own_formats -- --ignored --nocapture --test-threads 1`.
    #[test]
    #[ignore]
    fn real_own_formats() {
        let number: u64 = crate::disks::test_disk("DEWAKO_PART_DISK");
        let disk = || {
            disk_layout().unwrap().as_array().unwrap().iter()
                .find(|d| d["number"].as_u64() == Some(number)).unwrap().clone()
        };
        let run = |action: &str, part: Option<&Value>, edit: &dyn Fn(&mut Request)| {
            let d = disk();
            let mut r = Request { action: action.into(), disk: number, id: d["id"].as_str().unwrap().into(),
                partition: part.and_then(|p| p["number"].as_u64()), offset: part.and_then(|p| p["offset"].as_u64()),
                confirm: "yes".into(), ..Request::default() };
            edit(&mut r);
            let started = std::time::Instant::now();
            let result = apply_partition(r);
            println!("{action:<7} {:>5.1}s {result:?}", started.elapsed().as_secs_f64());
            result.unwrap();
        };
        // Waits for the partition at `offset` to be mounted with a letter, as the app shows it.
        let mounted = |offset: u64| {
            for _ in 0..120 {
                if let Some(p) = disk()["partitions"].as_array().unwrap().iter()
                    .find(|p| p["offset"].as_u64() == Some(offset) && p["letter"] != "" && p["fs"] != "") {
                    return p.clone();
                }
                std::thread::sleep(std::time::Duration::from_millis(500));
            }
            panic!("partition at {offset} never mounted with a letter");
        };
        let check = |p: &Value, fs: &str, label: &str| {
            println!("        {} {} {:?} {} MB free of {} MB", p["letter"], p["fs"], p["label"],
                p["free"].as_u64().unwrap_or(0) >> 20, p["size"].as_u64().unwrap() >> 20);
            assert_eq!((p["fs"].as_str().unwrap(), p["label"].as_str().unwrap()), (fs, label));
            let root = format!("{}:\\", p["letter"].as_str().unwrap());
            let file = format!("{root}dewako test.txt");
            std::fs::write(&file, "written after our own format").unwrap();
            assert_eq!(std::fs::read_to_string(&file).unwrap(), "written after our own format");
            std::fs::remove_file(&file).unwrap();
            let out = std::process::Command::new("chkdsk").arg(&root[..2]).output().unwrap();
            let text = String::from_utf8_lossy(&out.stdout);
            let verdict = text.lines().filter(|l| l.contains("problem") || l.contains("error") || l.contains("corrupt"))
                .collect::<Vec<_>>().join(" | ");
            println!("        chkdsk exit {:?}: {verdict}", out.status.code());
            assert_eq!(out.status.code(), Some(0), "{text}");
        };
        while let Some(p) = disk()["partitions"].as_array().unwrap().first().cloned() {
            run("delete", Some(&p), &|r| r.confirm = "protected".into());
        }
        run("create", None, &|r| (r.size_mb, r.fs, r.label) = (Some(120), Some("exFAT".into()), Some("Own exFAT".into())));
        let first = disk()["partitions"].as_array().unwrap().iter().find(|p| ordinary(p["type"].as_str().unwrap())).unwrap().clone();
        let p = mounted(first["offset"].as_u64().unwrap());
        check(&p, "exFAT", "Own exFAT");
        run("format", Some(&p), &|r| (r.fs, r.label) = (Some("FAT32".into()), Some("own fat".into())));
        let p = mounted(first["offset"].as_u64().unwrap());
        check(&p, "FAT32", "OWN FAT");
        run("create", None, &|r| (r.size_mb, r.fs, r.label) = (None, Some("FAT32".into()), Some("".into())));
        let second = disk()["partitions"].as_array().unwrap().iter()
            .find(|p| p["offset"].as_u64() != first["offset"].as_u64() && ordinary(p["type"].as_str().unwrap())).unwrap().clone();
        let p = mounted(second["offset"].as_u64().unwrap());
        check(&p, "FAT32", "");
        run("format", Some(&p), &|r| (r.fs, r.label) = (Some("exFAT".into()), Some("Ünïcode".into())));
        let p = mounted(second["offset"].as_u64().unwrap());
        check(&p, "exFAT", "Ünïcode");
        run("format", Some(&p), &|r| (r.fs, r.label) = (Some("NTFS".into()), Some("Own NTFS".into())));
        let p = mounted(second["offset"].as_u64().unwrap());
        check(&p, "NTFS", "Own NTFS");
        let p = mounted(first["offset"].as_u64().unwrap());
        run("format", Some(&p), &|r| (r.fs, r.label) = (Some("NTFS".into()), Some("".into())));
        let p = mounted(first["offset"].as_u64().unwrap());
        check(&p, "NTFS", "");
    }

    /// Resizing NTFS with files on it, then making room for a new partition on a full
    /// disk, on an empty spare or virtual disk of about 600 MB. chkdsk must stay clean and
    /// every file must read back the same. Run elevated with DEWAKO_PART_DISK set:
    /// `cargo test real_resize -- --ignored --nocapture --test-threads 1`.
    #[test]
    #[ignore]
    fn real_refs_extend() {
        // A ReFS volume on a virtual disk (on Windows 11 Pro, a Dev Drive of 50 GB or more):
        // it is extended by 4 GB through Windows, files stay, and a shrink is refused.
        // `DEWAKO_REFS_DISK=n cargo test real_refs_extend -- --ignored --nocapture` (elevated).
        let number: u64 = crate::disks::test_disk("DEWAKO_REFS_DISK");
        let disk = || {
            disk_layout().unwrap().as_array().unwrap().iter()
                .find(|d| d["number"].as_u64() == Some(number)).unwrap().clone()
        };
        let d = disk();
        assert!(d["model"].as_str().unwrap().contains("Virtual Disk"), "only on a virtual disk: {}", d["model"]);
        let p = d["partitions"].as_array().unwrap().iter().find(|p| p["fs"] == "ReFS").expect("a ReFS partition").clone();
        let root = format!("{}:\\", p["letter"].as_str().unwrap());
        let content: Vec<u8> = (0..3_000_000u32).map(|b| (b * 13 % 251) as u8).collect();
        std::fs::write(format!("{root}keep.bin"), &content).unwrap();
        let request = |mb: u64| Request { action: "resize".into(), disk: number, id: d["id"].as_str().unwrap().into(),
            partition: p["number"].as_u64(), offset: p["offset"].as_u64(), size_mb: Some(mb), confirm: "yes".into(), ..Request::default() };
        let before = p["size"].as_u64().unwrap() >> 20;
        let shrink = apply_partition(request(before - 1024));
        println!("shrink: {shrink:?}");
        assert!(shrink.unwrap_err().contains("only be extended"));
        let started = std::time::Instant::now();
        let grow = apply_partition(request(before + 4096));
        println!("extend: {:.1}s {grow:?}", started.elapsed().as_secs_f64());
        grow.unwrap();
        let after = disk()["partitions"].as_array().unwrap().iter().find(|q| q["offset"] == p["offset"]).unwrap().clone();
        println!("{} MB -> {} MB, volume {} MB free", before, after["size"].as_u64().unwrap() >> 20, after["free"].as_u64().unwrap_or(0) >> 20);
        assert_eq!(after["size"].as_u64().unwrap() >> 20, before + 4096);
        assert!(after["free"].as_u64().unwrap() > p["free"].as_u64().unwrap() + (3u64 << 30), "the file system grew too");
        assert!(std::fs::read(format!("{root}keep.bin")).unwrap() == content);
    }

    #[test]
    #[ignore]
    fn real_resize() {
        let number: u64 = crate::disks::test_disk("DEWAKO_PART_DISK");
        let disk = || {
            disk_layout().unwrap().as_array().unwrap().iter()
                .find(|d| d["number"].as_u64() == Some(number)).unwrap().clone()
        };
        let run = |action: &str, part: Option<&Value>, edit: &dyn Fn(&mut Request)| {
            let d = disk();
            let mut r = Request { action: action.into(), disk: number, id: d["id"].as_str().unwrap().into(),
                partition: part.and_then(|p| p["number"].as_u64()), offset: part.and_then(|p| p["offset"].as_u64()),
                confirm: "yes".into(), ..Request::default() };
            edit(&mut r);
            let started = std::time::Instant::now();
            let result = apply_partition(r);
            println!("{action:<7} {:>5.1}s {result:?}", started.elapsed().as_secs_f64());
            result
        };
        let mounted = |offset: u64| {
            for _ in 0..120 {
                if let Some(p) = disk()["partitions"].as_array().unwrap().iter()
                    .find(|p| p["offset"].as_u64() == Some(offset) && p["letter"] != "" && p["fs"] != "") {
                    return p.clone();
                }
                std::thread::sleep(std::time::Duration::from_millis(500));
            }
            panic!("partition at {offset} never mounted with a letter: {}", disk()["partitions"]);
        };
        let root = |p: &Value| format!("{}:\\", p["letter"].as_str().unwrap());
        let content = |i: usize| (0..(i % 7 + 1) * 700_000).map(|b| (b * 31 + i * 7) as u8).collect::<Vec<u8>>();
        let chkdsk = |p: &Value| {
            println!("        {} {} MB, {} MB free", p["letter"], p["size"].as_u64().unwrap() >> 20, p["free"].as_u64().unwrap_or(0) >> 20);
            let out = std::process::Command::new("chkdsk").arg(&root(p)[..2]).output().unwrap();
            let text = String::from_utf8_lossy(&out.stdout);
            assert_eq!(out.status.code(), Some(0), "{text}");
        };
        let same = |p: &Value, files: &[usize]| {
            for &i in files {
                let got = std::fs::read(format!("{}data\\file{i}.bin", root(p))).unwrap();
                assert!(got == content(i), "file{i} changed");
            }
        };
        while let Some(p) = disk()["partitions"].as_array().unwrap().first().cloned() {
            run("delete", Some(&p), &|r| r.confirm = "protected".into()).unwrap();
        }
        run("create", None, &|r| (r.size_mb, r.fs, r.label) = (Some(300), Some("NTFS".into()), Some("Resized".into()))).unwrap();
        let offset = disk()["partitions"].as_array().unwrap().iter()
            .find(|p| ordinary(p["type"].as_str().unwrap())).unwrap()["offset"].as_u64().unwrap();
        let p = mounted(offset);
        if std::env::var("DEWAKO_WINDOWS_FORMAT").is_ok() {
            // The same test on a volume Windows' own formatter wrote.
            let out = std::process::Command::new("powershell")
                .args(["-NoProfile", "-Command", &format!("Format-Volume -DriveLetter {} -FileSystem NTFS -NewFileSystemLabel Resized -Force",
                    &root(&p)[..1])])
                .output().unwrap();
            assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stdout));
        }
        let p = mounted(offset);
        // Fill most of it, then free every other file, so files are left all over it.
        std::fs::create_dir(format!("{}data", root(&p))).unwrap();
        let mut files = Vec::new();
        for i in 0..80 {
            if std::fs::write(format!("{}data\\file{i}.bin", root(&p)), content(i)).is_err() {
                break;
            }
            files.push(i);
        }
        files.retain(|i| i % 2 == 0 || std::fs::remove_file(format!("{}data\\file{i}.bin", root(&p))).is_err());
        println!("        {} files kept", files.len());
        chkdsk(&mounted(offset));
        assert!(run("resize", Some(&p), &|r| r.size_mb = Some(20)).is_err(), "too small must be refused");
        same(&mounted(offset), &files);
        run("resize", Some(&p), &|r| r.size_mb = Some(200)).unwrap();
        let p = mounted(offset);
        assert_eq!(p["size"].as_u64().unwrap() >> 20, 200);
        chkdsk(&p);
        same(&p, &files);
        run("resize", Some(&p), &|r| r.size_mb = Some(400)).unwrap();
        let p = mounted(offset);
        assert_eq!(p["size"].as_u64().unwrap() >> 20, 400);
        chkdsk(&p);
        same(&p, &files);
        // Fill the rest of the disk, then make room for a new partition out of the first.
        run("create", None, &|r| (r.size_mb, r.fs, r.label) = (None, Some("exFAT".into()), Some("Rest".into()))).unwrap();
        let p = mounted(offset);
        run("split", Some(&p), &|r| (r.size_mb, r.fs, r.label) = (Some(100), Some("NTFS".into()), Some("Split".into()))).unwrap();
        let p = mounted(offset);
        assert!(p["size"].as_u64().unwrap() >> 20 <= 300);
        chkdsk(&p);
        same(&p, &files);
        let new = disk()["partitions"].as_array().unwrap().iter()
            .find(|q| q["offset"].as_u64().unwrap() > offset && q["size"].as_u64().unwrap() >> 20 == 100).cloned()
            .expect("the new 100 MB partition");
        let new = mounted(new["offset"].as_u64().unwrap());
        assert_eq!(new["label"], "Split");
        chkdsk(&new);
    }

    /// Rolls back every interrupted exFAT resize left by a failed `real_exfat_resize`.
    #[test]
    #[ignore]
    fn real_exfat_rollback() {
        for u in crate::exfatresize::pending() {
            crate::disks::require_disposable(u.disk.into());
            println!("{}: {:?}", u.what, crate::native::exfat_rollback(&u.id));
        }
        assert!(crate::exfatresize::pending().is_empty());
    }

    /// exFAT resize and split end to end, on an empty spare or virtual disk of about 1 GB.
    /// The volume is formatted by Windows and filled with nested folders, a folder big
    /// enough to span clusters, files freed all over it and a large file written into the
    /// holes (so it is fragmented, with a FAT chain). It is shrunk (moving files down),
    /// grown far enough that the FAT needs more room (moving the heap and renumbering
    /// every cluster), and split. chkdsk must stay clean and every file read back the
    /// same. Run elevated with DEWAKO_PART_DISK set:
    /// `cargo test real_exfat_resize -- --ignored --nocapture --test-threads 1`.
    #[test]
    #[ignore]
    fn real_exfat_resize() {
        let number: u64 = crate::disks::test_disk("DEWAKO_PART_DISK");
        let disk = || {
            disk_layout().unwrap().as_array().unwrap().iter()
                .find(|d| d["number"].as_u64() == Some(number)).unwrap().clone()
        };
        let model = disk()["model"].as_str().unwrap_or("").to_string();
        assert!(model.contains("Virtual Disk"), "disk {number} is \"{model}\", not a virtual disk: refusing to erase it");
        let run = |action: &str, part: Option<&Value>, edit: &dyn Fn(&mut Request)| {
            let d = disk();
            let mut r = Request { action: action.into(), disk: number, id: d["id"].as_str().unwrap().into(),
                partition: part.and_then(|p| p["number"].as_u64()), offset: part.and_then(|p| p["offset"].as_u64()),
                confirm: "yes".into(), ..Request::default() };
            edit(&mut r);
            let started = std::time::Instant::now();
            let result = apply_partition(r);
            println!("{action:<7} {:>5.1}s {result:?}", started.elapsed().as_secs_f64());
            result
        };
        let mounted = |offset: u64| {
            for _ in 0..120 {
                if let Some(p) = disk()["partitions"].as_array().unwrap().iter()
                    .find(|p| p["offset"].as_u64() == Some(offset) && p["letter"] != "" && p["fs"] != "") {
                    return p.clone();
                }
                std::thread::sleep(std::time::Duration::from_millis(500));
            }
            panic!("partition at {offset} never mounted with a letter: {}", disk()["partitions"]);
        };
        let root = |p: &Value| format!("{}:\\", p["letter"].as_str().unwrap());
        let content = |i: usize, len: usize| (0..len).map(|b| (b * 31 + i * 7 + b / 4093) as u8).collect::<Vec<u8>>();
        // The exFAT layout, from the volume's boot sector: (cluster size, FAT length, heap start).
        let geometry = |p: &Value| {
            let mut boot = vec![0u8; 4096]; // a whole sector on 512-byte and 4K disks alike
            let volume = std::fs::File::open(format!(r"\\.\{}:", p["letter"].as_str().unwrap())).ok()?;
            std::os::windows::fs::FileExt::seek_read(&volume, &mut boot, 0).ok()?;
            let g = crate::exfatresize::geometry(&boot).ok()?;
            Some((g.cs, g.fat_len, g.heap))
        };
        let chkdsk = |p: &Value| {
            println!("        {} {} {} MB, {} MB free, exFAT (cluster, FAT, heap) {:?}", p["letter"], p["fs"], p["size"].as_u64().unwrap() >> 20,
                p["free"].as_u64().unwrap_or(0) >> 20, if p["fs"] == "exFAT" { geometry(p) } else { None });
            let out = std::process::Command::new("chkdsk").arg(&root(p)[..2]).output().unwrap();
            let text = String::from_utf8_lossy(&out.stdout);
            assert_eq!(out.status.code(), Some(0), "{text}");
        };
        // Every file kept, by path under the root, with its content.
        let mut files: Vec<(String, Vec<u8>)> = Vec::new();
        let same = |p: &Value, files: &[(String, Vec<u8>)]| {
            for (path, data) in files {
                let got = std::fs::read(format!("{}{path}", root(p))).unwrap_or_else(|e| panic!("{path}: {e}"));
                assert!(&got == data, "{path} changed");
            }
        };
        while let Some(p) = disk()["partitions"].as_array().unwrap().first().cloned() {
            run("delete", Some(&p), &|r| r.confirm = "protected".into()).unwrap();
        }
        run("create", None, &|r| (r.size_mb, r.fs, r.label) = (Some(400), Some("exFAT".into()), Some("ExResize".into()))).unwrap();
        let offset = disk()["partitions"].as_array().unwrap().iter()
            .find(|p| ordinary(p["type"].as_str().unwrap())).unwrap()["offset"].as_u64().unwrap();
        let p = mounted(offset);
        // Windows' own formatter, as on a real drive; DEWAKO_EXFAT_CLUSTER picks the
        // cluster size (small clusters make the FAT outgrow its room sooner).
        let unit = std::env::var("DEWAKO_EXFAT_CLUSTER").map(|c| format!(" -AllocationUnitSize {c}")).unwrap_or_default();
        let out = std::process::Command::new("powershell")
            .args(["-NoProfile", "-Command", &format!("Format-Volume -DriveLetter {} -FileSystem exFAT -NewFileSystemLabel ExResize -Force{unit}",
                &root(&p)[..1])])
            .output().unwrap();
        assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stdout));
        let p = mounted(offset);
        let r = root(&p);
        std::fs::create_dir_all(format!("{r}data\\deep\\deeper\\deepest")).unwrap();
        std::fs::create_dir_all(format!("{r}data\\many")).unwrap();
        // A folder of 300 entries with long names spans several clusters.
        for i in 0..300 {
            let path = format!("data\\many\\a file with a rather long name number {i:04}.txt");
            let data = content(i, 100 + i * 13);
            std::fs::write(format!("{r}{path}"), &data).unwrap();
            files.push((path, data));
        }
        // Fill the volume, then free every other file, so files are left all over it.
        let mut written = Vec::new();
        for i in 0..400 {
            let dir = ["data", "data\\deep", "data\\deep\\deeper", "data\\deep\\deeper\\deepest"][i % 4];
            let path = format!("{dir}\\file{i}.bin");
            let data = content(i, (i % 7 + 1) * 300_000);
            if std::fs::write(format!("{r}{path}"), &data).is_err() {
                let _ = std::fs::remove_file(format!("{r}{path}"));
                break;
            }
            written.push((i, path, data));
        }
        for (i, path, data) in written {
            if i % 2 == 1 {
                std::fs::remove_file(format!("{r}{path}")).unwrap();
            } else {
                files.push((path, data));
            }
        }
        // A large file written into the holes: fragmented, so it has a FAT chain.
        let big = content(9999, 40 << 20);
        std::fs::write(format!("{r}data\\fragmented.bin"), &big).unwrap();
        files.push(("data\\fragmented.bin".into(), big));
        println!("        {} files kept", files.len());
        chkdsk(&mounted(offset));
        same(&mounted(offset), &files);

        let p = mounted(offset);
        assert!(run("resize", Some(&p), &|r| r.size_mb = Some(20)).is_err(), "too small must be refused");
        same(&mounted(offset), &files);
        let used = (p["size"].as_u64().unwrap() - p["free"].as_u64().unwrap()) >> 20;
        let target = used + 40;
        run("resize", Some(&p), &|r| r.size_mb = Some(target)).unwrap();
        let p = mounted(offset);
        assert_eq!(p["size"].as_u64().unwrap() >> 20, target);
        chkdsk(&p);
        same(&p, &files);
        // Far enough that the FAT outgrows its room: the heap moves.
        run("resize", Some(&p), &|r| r.size_mb = Some(900)).unwrap();
        let p = mounted(offset);
        assert_eq!(p["size"].as_u64().unwrap() >> 20, 900);
        assert!(p["free"].as_u64().unwrap() >> 20 > 900 - target - 20, "the file system did not grow: {p}");
        chkdsk(&p);
        same(&p, &files);
        // Still writable after both.
        std::fs::write(format!("{}data\\after.bin", root(&p)), content(77, 5 << 20)).unwrap();
        files.push(("data\\after.bin".into(), content(77, 5 << 20)));
        // Fill the rest of the disk, then make room for a new partition out of this one.
        run("create", None, &|r| (r.size_mb, r.fs, r.label) = (None, Some("NTFS".into()), Some("Rest".into()))).unwrap();
        let p = mounted(offset);
        run("split", Some(&p), &|r| (r.size_mb, r.fs, r.label) = (Some(100), Some("NTFS".into()), Some("Split".into()))).unwrap();
        let p = mounted(offset);
        assert!(p["size"].as_u64().unwrap() >> 20 <= 800);
        chkdsk(&p);
        same(&p, &files);
        let new = disk()["partitions"].as_array().unwrap().iter()
            .find(|q| q["offset"].as_u64().unwrap() > offset && q["size"].as_u64().unwrap() >> 20 == 100).cloned()
            .expect("the new 100 MB partition");
        let new = mounted(new["offset"].as_u64().unwrap());
        assert_eq!(new["label"], "Split");
        chkdsk(&new);
        assert!(crate::exfatresize::pending().is_empty(), "an undo record was left behind");
    }

    /// The clone engine end to end, on two empty spare or virtual disks: the source
    /// (about 800 MB) gets exFAT, FAT16, FAT32 and NTFS partitions with files left all
    /// over them, and the target (about 1 GB) receives a Smart clone, an Update after
    /// files change, an Exact clone, and a Smart clone that converts the partition table
    /// (to MBR from GPT, or to GPT from MBR) and grows the last partition. Every copy
    /// that Windows mounts must pass chkdsk and hold the same files. Run elevated with
    /// DEWAKO_CLONE_SOURCE and DEWAKO_CLONE_TARGET set:
    /// `cargo test real_fast_clone -- --ignored --nocapture --test-threads 1`.
    #[test]
    #[ignore]
    fn real_fast_clone() {
        let number = |name: &str| std::env::var(name).expect(name).parse::<u64>().unwrap();
        let (source, target) = (number("DEWAKO_CLONE_SOURCE"), number("DEWAKO_CLONE_TARGET"));
        for n in [source, target] {
            crate::disks::require_disposable(n);
        }
        let disk = |n: u64| {
            disk_layout().unwrap().as_array().unwrap().iter()
                .find(|d| d["number"].as_u64() == Some(n)).unwrap().clone()
        };
        // This test erases both disks: only Windows virtual disks (VHD/VHDX) are allowed.
        for n in [source, target] {
            let model = disk(n)["model"].as_str().unwrap_or("").to_string();
            assert!(model.contains("Virtual Disk"), "disk {n} is \"{model}\", not a virtual disk: refusing to erase it");
        }
        let run = |n: u64, action: &str, part: Option<&Value>, edit: &dyn Fn(&mut Request)| {
            let d = disk(n);
            let mut r = Request { action: action.into(), disk: n, id: d["id"].as_str().unwrap().into(),
                partition: part.and_then(|p| p["number"].as_u64()), offset: part.and_then(|p| p["offset"].as_u64()),
                confirm: "protected".into(), ..Request::default() };
            edit(&mut r);
            apply_partition(r).unwrap();
        };
        let lettered = |n: u64, offset: u64| {
            for i in 0..80 {
                let p = disk(n)["partitions"].as_array().unwrap().iter().find(|p| p["offset"].as_u64() == Some(offset)).cloned();
                if let Some(p) = p.filter(|p| p["letter"] != "" && p["fs"] != "") {
                    return p;
                }
                if i == 20 {
                    // Windows did not give the copy a letter of its own: lend one.
                    let used: Vec<String> = disk_layout().unwrap().as_array().unwrap().iter()
                        .flat_map(|d| d["partitions"].as_array().unwrap().clone())
                        .filter_map(|p| p["letter"].as_str().map(String::from)).collect();
                    let free = ('M'..='Y').map(String::from).find(|l| !used.contains(l)).unwrap();
                    let p = disk(n)["partitions"].as_array().unwrap().iter().find(|p| p["offset"].as_u64() == Some(offset)).cloned().unwrap();
                    run(n, "letter", Some(&p), &|r| r.letter = Some(free.clone()));
                }
                std::thread::sleep(std::time::Duration::from_millis(500));
            }
            panic!("partition at {offset} on disk {n} never mounted: {}", disk(n)["partitions"]);
        };
        let root = |p: &Value| format!("{}:\\", p["letter"].as_str().unwrap());
        let content = |i: usize| (0..(i % 5 + 1) * 500_000).map(|b| (b * 13 + i * 3) as u8).collect::<Vec<u8>>();
        let target_id = || crate::disks::list().as_array().unwrap().iter()
            .find(|d| d["number"].as_u64() == Some(target)).unwrap()["id"].as_str().unwrap().to_string();
        let clone = |mode: &str, table: &str, grow: bool| {
            let clock = std::time::Instant::now();
            crate::clone::start_clone(source as u32, target as u32, target_id(), "ERASE".into(), true, true,
                Some(mode.into()), Some(table.into()), Some(grow), std::env::var("DEWAKO_IO").ok()).unwrap();
            while crate::clone::clone_status().is_some_and(|p| p.running) {
                std::thread::sleep(std::time::Duration::from_millis(100));
            }
            let p = crate::clone::clone_status().unwrap();
            println!("{mode}/{table}: {:.1}s, {} MB compared or copied, {} MB written, average {} MB/s. {}",
                clock.elapsed().as_secs_f64(), p.total >> 20, p.written >> 20, p.average / 1_000_000, p.message);
            assert!(p.message.starts_with("Finished."), "{}", p.message);
            assert_eq!((p.done, p.bad_bytes, p.mismatched), (p.total, 0, 0));
            p
        };
        // Every copied volume opens, passes chkdsk and has the source's files.
        let check = |kept: &[(String, u64, Vec<usize>)]| {
            for (fs, offset, files) in kept {
                let copy = lettered(target, *offset);
                assert_eq!(copy["fs"].as_str(), Some(fs.as_str()));
                for &i in files {
                    let got = std::fs::read(format!("{}f{i}.bin", root(&copy))).unwrap();
                    assert!(got == content(i), "{fs} f{i} differs");
                }
                let out = std::process::Command::new("chkdsk").arg(&root(&copy)[..2]).output().unwrap();
                println!("    {fs} on {}: {} files match, chkdsk exit {:?}", root(&copy), files.len(), out.status.code());
                assert_eq!(out.status.code(), Some(0), "{}", String::from_utf8_lossy(&out.stdout));
            }
        };

        for n in [source, target] {
            while let Some(p) = disk(n)["partitions"].as_array().unwrap().first().cloned() {
                run(n, "delete", Some(&p), &|_| {});
            }
        }
        let gpt_source = disk(source)["style"] == "GPT";
        let made = [("exFAT", Some(200)), ("FAT", Some(100)), ("FAT32", Some(200)), ("NTFS", None)];
        let mut kept: Vec<(String, u64, Vec<usize>)> = Vec::new();
        for (fs, size) in made {
            let before: Vec<u64> = disk(source)["partitions"].as_array().unwrap().iter().filter_map(|p| p["offset"].as_u64()).collect();
            let ours = if fs == "FAT" { "exFAT" } else { fs };
            run(source, "create", None, &|r| (r.size_mb, r.fs, r.label) = (size, Some(ours.into()), Some("Src".into())));
            let offset = disk(source)["partitions"].as_array().unwrap().iter()
                .filter_map(|p| p["offset"].as_u64()).find(|o| !before.contains(o)).unwrap();
            let mut p = lettered(source, offset);
            if fs == "FAT" {
                // FAT16, from Windows' own formatter: this app writes no FAT16.
                let out = std::process::Command::new("powershell")
                    .args(["-NoProfile", "-Command", &format!("Format-Volume -DriveLetter {} -FileSystem FAT -Force", &root(&p)[..1])])
                    .output().unwrap();
                assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
                p = lettered(source, offset);
            }
            let mut files = Vec::new();
            for i in 0..50 {
                if std::fs::write(format!("{}f{i}.bin", root(&p)), content(i)).is_err() {
                    break;
                }
                files.push(i);
            }
            files.retain(|i| i % 3 != 0 || std::fs::remove_file(format!("{}f{i}.bin", root(&p))).is_err());
            let fs = lettered(source, offset)["fs"].as_str().unwrap().to_string();
            println!("source {fs}: {} files", files.len());
            kept.push((fs, offset, files));
        }

        let smart = clone("smart", "keep", false);
        assert!(smart.total < smart.source_size / 2, "free space was copied");
        assert!(smart.message.contains("FAT16 (used space)") || smart.message.contains("FAT (used space)"), "{}", smart.message);
        check(&kept);

        // Change files on the source; the update writes only what changed.
        for (_, offset, files) in kept.iter_mut() {
            let p = lettered(source, *offset);
            std::fs::write(format!("{}f{}.bin", root(&p), files[1]), content(files[1] + 1)).unwrap();
            std::fs::remove_file(format!("{}f{}.bin", root(&p), files[2])).unwrap();
            files.remove(2);
        }
        for (_, _, files) in kept.iter_mut() {
            files.remove(1); // its content changed; checked below on its own
        }
        let updated = clone("update", "keep", false);
        assert!(updated.written < smart.total / 4, "the update rewrote too much");
        check(&kept);

        let exact = clone("exact", "keep", false);
        assert_eq!(exact.written, exact.source_size);
        assert!(exact.message.contains("same disk IDs"));

        let to = if gpt_source { "mbr" } else { "gpt" };
        let converted = clone("smart", to, true);
        assert!(converted.message.contains(&format!("converted to {}", to.to_uppercase())), "{}", converted.message);
        assert!(converted.message.contains("Verified"), "{}", converted.message);
        assert_eq!(disk(target)["style"].as_str().unwrap().to_lowercase(), to);
        if converted.message.contains("left the copy's volumes unmounted") {
            // Not a pass: the copy was written and verified, but this computer did not
            // mount it, so its files and the grow could not be checked.
            eprintln!("NOT CHECKED: files and grow of the converted copy ({})", converted.message);
        } else {
            assert!(converted.message.contains("partition was grown"), "{}", converted.message);
            check(&kept);
            let last = disk(target)["partitions"].as_array().unwrap().iter().map(|p| p["offset"].as_u64().unwrap() + p["size"].as_u64().unwrap()).max().unwrap();
            assert!(last > disk(source)["size"].as_u64().unwrap(), "the last partition was not grown: {}", disk(target)["partitions"]);
        }

        if std::env::var("DEWAKO_BENCH").is_ok() {
            bench(source as u32, target as u32);
        }
    }

    /// The old engine against the new one on the same two disks, both offline, in the
    /// same session. Times include each engine's verify.
    #[cfg(windows)]
    fn bench(source: u32, target: u32) {
        use std::os::windows::fs::OpenOptionsExt;
        #[link(name = "kernel32")]
        unsafe extern "system" {
            fn GetCurrentProcess() -> isize;
            fn GetProcessTimes(h: isize, c: *mut u64, e: *mut u64, k: *mut u64, u: *mut u64) -> i32;
            fn K32GetProcessMemoryInfo(h: isize, counters: *mut u8, size: u32) -> i32;
        }
        let cpu = || {
            let (mut c, mut e, mut k, mut u) = (0, 0, 0, 0);
            // SAFETY: plain out-parameters for the current process.
            unsafe { GetProcessTimes(GetCurrentProcess(), &mut c, &mut e, &mut k, &mut u) };
            (k + u) as f64 / 1e7
        };
        let peak = || {
            let mut counters = [0u8; 80];
            counters[..4].copy_from_slice(&80u32.to_le_bytes());
            // SAFETY: the buffer is as large as the size passed.
            unsafe { K32GetProcessMemoryInfo(GetCurrentProcess(), counters.as_mut_ptr(), 80) };
            u64::from_le_bytes(counters[8..16].try_into().unwrap()) >> 20
        };
        let open = |n: u32| std::fs::OpenOptions::new().read(true).write(true).share_mode(3)
            .open(format!(r"\\.\PhysicalDrive{n}")).unwrap();
        let (mut src, mut dst) = (open(source), open(target));
        crate::disks::set_offline(&src, true).unwrap();
        crate::disks::set_offline(&dst, true).unwrap();
        let size = disk_layout().unwrap().as_array().unwrap().iter()
            .find(|d| d["number"].as_u64() == Some(u64::from(source))).unwrap()["size"].as_u64().unwrap();
        let report = |name: &str, bytes: u64, run: &mut dyn FnMut()| {
            let (clock, c0) = (std::time::Instant::now(), cpu());
            run();
            let seconds = clock.elapsed().as_secs_f64();
            println!("BENCH {name:<44} {seconds:>6.2} s {:>7.0} MB/s over {:>5} MB, CPU {:>5.2} s, peak memory {} MB",
                bytes as f64 / seconds / 1e6, bytes >> 20, cpu() - c0, peak());
        };
        let never = || false;
        // The engine this replaced: 1 MB pieces, read then write, then verify by reading both disks.
        report("old: every sector, then verify both disks", 2 * size, &mut || {
            crate::imaging::copy_image(&mut src, &mut dst, size, |_, _| {}, |_, _| {}, never).unwrap();
            let (mut a, mut b) = (vec![0u8; 1 << 20], vec![0u8; 1 << 20]);
            let mut at = 0;
            while at < size {
                crate::imaging::read_at(&mut dst, at, &mut b).unwrap();
                crate::imaging::read_at(&mut src, at, &mut a).unwrap();
                assert!(a == b);
                at += 1 << 20;
            }
        });
        let mut pieces = Vec::new();
        report("new exact: every sector, then hash verify", 2 * size, &mut || {
            let copied = crate::fastcopy::copy_ranges(&mut src, &mut dst, &[(0, size)], &mut |_, _, _| {}, &never).unwrap().unwrap();
            assert_eq!(crate::fastcopy::verify_pieces(&mut src, &mut dst, &copied.pieces, &mut |_, _, _| {}, &never).unwrap(), Some(0));
            pieces = copied.pieces;
        });
        let parts = {
            let l = crate::disks::sys::ioctl(&src, 0x0007_0050, &[], 65536).unwrap();
            let count = u32::from_le_bytes(l[4..8].try_into().unwrap()) as usize;
            (0..count).map(|i| &l[48 + 144 * i..]).filter(|e| e[16..24] != [0; 8])
                .map(|e| (u64::from_le_bytes(e[8..16].try_into().unwrap()), u64::from_le_bytes(e[16..24].try_into().unwrap())))
                .collect::<Vec<_>>()
        };
        let mut ranges = Vec::new();
        report("new smart: map used space", size, &mut || ranges = crate::fastcopy::used_on_disk(&mut src, size, &parts));
        let used = crate::fastcopy::total(&ranges);
        report("new smart: used space, then hash verify", 2 * used, &mut || {
            let copied = crate::fastcopy::copy_ranges(&mut src, &mut dst, &ranges, &mut |_, _, _| {}, &never).unwrap().unwrap();
            assert_eq!(crate::fastcopy::verify_pieces(&mut src, &mut dst, &copied.pieces, &mut |_, _, _| {}, &never).unwrap(), Some(0));
        });
        report("new update: nothing changed", 2 * used, &mut || {
            let done = crate::fastcopy::update_ranges(&mut src, &mut dst, &ranges, &mut |_, _, _| {}, &never).unwrap().unwrap();
            assert!(done.written.is_empty());
        });
        report("read only: source, 8 MB pieces", size, &mut || {
            let mut b = vec![0u8; 8 << 20];
            let mut at = 0;
            while at < size {
                crate::imaging::read_at(&mut src, at, &mut b[..((size - at).min(8 << 20)) as usize]).unwrap();
                at += 8 << 20;
            }
        });
        for piece in [1usize, 4, 8, 16] {
            report(&format!("new copy, every sector, {piece} MB pieces"), size, &mut || {
                crate::fastcopy::copy_with(&mut src, &mut dst, &[(0, size)], piece << 20, &mut |_, _, _| {}, &never).unwrap().unwrap();
            });
        }
        drop(pieces);
        crate::disks::set_offline(&src, false).unwrap();
        crate::disks::set_offline(&dst, false).unwrap();
    }

    #[test]
    fn protected_partitions_need_protected_typed_and_allow_only_delete_or_format() {
        let mut r = request("delete");
        (r.partition, r.offset) = (Some(2), Some(999));
        assert!(plan(&r, &layout()).unwrap_err().contains("PROTECTED"));
        r.confirm = "Protected".into();
        assert!(plan(&r, &layout()).is_ok());
        r.action = "format".into();
        assert!(plan(&r, &layout()).is_ok());
        r.action = "letter".into();
        r.letter = Some("Q".into());
        assert!(plan(&r, &layout()).unwrap_err().contains("only Delete and Format"));
        // A partition Windows is using stays locked whatever is typed.
        let mut layout = layout();
        layout[1]["partitions"][1]["locked"] = json!(true);
        r.action = "delete".into();
        assert!(plan(&r, &layout).unwrap_err().contains("locked"));
    }

    #[test]
    fn bad_values_are_refused() {
        let mut r = request("format");
        r.fs = Some("FAT32".into());
        r.label = Some("Ärger".into()); // FAT32 labels are plain ASCII
        assert!(plan(&r, &layout()).unwrap_err().contains("A-Z"));
        r.label = Some("Plain".into());
        assert!(plan(&r, &layout()).is_ok(), "FAT32 above 32 GB is fine with this app's formatter");
        let mut r = request("format");
        r.label = Some("a\";Stop-Computer".into());
        assert!(plan(&r, &layout()).is_err());
        let mut r = request("letter");
        r.letter = Some("C".into());
        assert!(plan(&r, &layout()).is_err());
    }
}
