//! Starts PhotoRec and TestDisk, after making sure results cannot land on the scanned drive.
use serde::Serialize;
use serde_json::Value;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::Mutex;
use std::time::Instant;

/// File families PhotoRec 7.2 accepts. Anything else is refused.
const TYPES: &[&str] = &[
    "jpg", "gif", "png", "bmp", "tif", "raf", "orf", "rw2", "x3f", "crw", "psd", "mov", "mkv",
    "riff", "mpg", "flv", "asf", "mp3", "flac", "ogg", "doc", "zip", "pdf", "txt", "rar", "7z",
    "gz", "tar", "pst", "sqlite",
];

/// The destination must be on a known drive letter that belongs to another physical drive.
fn check_destination(source: u32, folder: &str, drives: &Value) -> Result<(), String> {
    let mut chars = folder.chars();
    let (Some(letter), Some(':'), Some('\\')) = (chars.next(), chars.next(), chars.next()) else {
        return Err("Choose a folder on a local drive, such as D:\\Recovered.".into());
    };
    let wanted = format!("{}:", letter.to_ascii_uppercase());
    let owners: Vec<u64> = drives
        .as_array()
        .into_iter()
        .flatten()
        .filter(|d| {
            d["volumes"]
                .as_array()
                .into_iter()
                .flatten()
                .any(|v| v["letter"] == wanted.as_str())
        })
        .filter_map(|d| d["id"].as_u64())
        .collect();
    if owners.is_empty() {
        return Err(format!(
            "Cannot tell which physical drive {wanted} is on, so it is not allowed."
        ));
    }
    if owners.contains(&u64::from(source)) {
        return Err(format!(
            "{wanted} is on the drive being recovered. Saving there can destroy the lost files."
        ));
    }
    Ok(())
}

fn fileopt(types: &[String]) -> Result<String, String> {
    if types.is_empty() {
        return Ok("fileopt,everything,enable".into());
    }
    let mut options = String::from("fileopt,everything,disable");
    for t in types {
        if !TYPES.contains(&t.as_str()) {
            return Err(format!("Unknown file type: {t}"));
        }
        options.push_str(&format!(",{t},enable"));
    }
    Ok(options)
}

/// SHA-256 fingerprints of the programs and libraries in TestDisk 7.2 (64-bit).
const TOOL_HASHES: &str = include_str!("tool_hashes.txt");

/// These run with administrator rights, so every file Windows could load from their
/// folder must be exactly the one listed.
fn verify(folder: &Path, name: &str, hashes: &str) -> Result<(), String> {
    use sha2::{Digest, Sha256};
    let known: BTreeMap<String, &str> = hashes
        .lines()
        .filter_map(|line| line.split_once("  "))
        .map(|(hash, file)| (file.trim().to_ascii_lowercase(), hash))
        .collect();
    let refuse = |file: &str| {
        Err(format!(
            "{file} in the tools folder is not the expected TestDisk 7.2 file, so nothing was run. \
             Extract a fresh copy from cgsecurity.org."
        ))
    };
    if !known.contains_key(&name.to_ascii_lowercase()) {
        return refuse(name);
    }
    for entry in std::fs::read_dir(folder).map_err(|e| e.to_string())? {
        let path = entry.map_err(|e| e.to_string())?.path();
        let file = path.file_name().unwrap_or_default().to_string_lossy().into_owned();
        let lower = file.to_ascii_lowercase();
        let loadable = [".exe", ".dll", ".local", ".manifest"];
        if !loadable.iter().any(|end| lower.ends_with(end)) {
            continue;
        }
        let Some(expected) = known.get(&lower) else {
            return refuse(&file);
        };
        let bytes = std::fs::read(&path).map_err(|e| format!("Could not read {file}: {e}"))?;
        let actual: String = Sha256::digest(&bytes).iter().map(|b| format!("{b:02x}")).collect();
        if actual != *expected {
            return refuse(&file);
        }
    }
    Ok(())
}

/// Looks for the bundled tools in the folders above the app, and checks them.
fn tool(name: &str) -> Result<PathBuf, String> {
    let exe = std::env::current_exe().map_err(|e| e.to_string())?;
    let folder = exe
        .ancestors()
        .map(|dir| dir.join("tools").join("testdisk").join("testdisk-7.2"))
        .find(|dir| dir.join(name).is_file())
        .ok_or_else(|| format!("{name} was not found in the tools folder."))?;
    verify(&folder, name, TOOL_HASHES)?;
    Ok(folder.join(name))
}

/// Opens a program in its own window with an administrator prompt. Values travel
/// through environment variables, so no path is ever parsed as PowerShell code.
pub fn run_elevated(program: &PathBuf, arguments: &str, folder: &str) -> Result<(), String> {
    let root = std::env::var("SystemRoot").unwrap_or_else(|_| r"C:\Windows".into());
    let shell = format!(r"{root}\System32\WindowsPowerShell\v1.0\powershell.exe");
    let mut command = std::process::Command::new(shell);
    command
        .args(["-NoProfile", "-NonInteractive", "-Command"])
        .arg("$ErrorActionPreference='Stop'; $a=@{}; if ($env:DST_ARGS) { $a.ArgumentList=$env:DST_ARGS }; Start-Process -FilePath $env:DST_EXE @a -WorkingDirectory ([WildcardPattern]::Escape($env:DST_DIR)) -Verb RunAs")
        .env("DST_EXE", program)
        .env("DST_ARGS", arguments)
        .env("DST_DIR", folder);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        command.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
    }
    let out = command.output().map_err(|e| e.to_string())?;
    if out.status.success() {
        Ok(())
    } else {
        Err("The tool did not start. The administrator prompt may have been declined.".into())
    }
}

/// Validates a destination folder and returns its real path with the drive list.
pub fn destination(source: u32, folder: &str) -> Result<(String, Value), String> {
    // Resolve links first, so a junction cannot point back at the source drive.
    let real = std::fs::canonicalize(folder)
        .map_err(|_| "That folder does not exist. Create it first.".to_string())?;
    if !real.is_dir() {
        return Err("The destination must be a folder.".into());
    }
    let real = real.to_string_lossy();
    let real = real.strip_prefix(r"\\?\").unwrap_or(&real);
    let drives = crate::list_drives()?;
    if !drives
        .as_array()
        .into_iter()
        .flatten()
        .any(|d| d["id"].as_u64() == Some(source.into()))
    {
        return Err("The source drive is no longer connected.".into());
    }
    check_destination(source, real, &drives)?;
    crate::disks::authorize_path(real)?;
    Ok((real.to_string(), drives))
}

/// The whole physical drive, or one of its volumes when a letter is given.
fn device_path(source: u32, volume: Option<&str>, drives: &Value) -> Result<String, String> {
    let Some(letter) = volume else {
        return Ok(format!(r"\\.\PhysicalDrive{source}"));
    };
    let ours = drives.as_array().into_iter().flatten().any(|d| {
        d["id"].as_u64() == Some(source.into())
            && d["volumes"]
                .as_array()
                .into_iter()
                .flatten()
                .any(|v| v["letter"] == letter)
    });
    if ours {
        Ok(format!(r"\\.\{letter}"))
    } else {
        Err(format!("{letter} is not on the chosen drive."))
    }
}

/// `method` is "photorec" (scan by file type) or "testdisk" (undelete and partitions).
#[tauri::command(async)]
pub fn start_recovery(
    method: String,
    source: u32,
    folder: String,
    types: Vec<String>,
    volume: Option<String>,
) -> Result<String, String> {
    let (real, drives) = destination(source, &folder)?;
    let device = device_path(source, volume.as_deref(), &drives)?;
    if method == "photorec" {
        // Fails without administrator rights, before any folder is created.
        crate::imaging::open_drive(source)?;
    }

    let (name, options) = match method.as_str() {
        "photorec" => ("photorec_win.exe", Some(fileopt(&types)?)),
        "testdisk" => ("testdisk_win.exe", None),
        _ => return Err(format!("Unknown recovery method: {method}")),
    };
    let program = tool(name)?;
    let stamp = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_err(|e| e.to_string())?
        .as_secs();
    let output = format!(r"{}\Dewako_recovery_{stamp}", real.trim_end_matches('\\'));
    std::fs::create_dir(&output).map_err(|e| format!("Could not create {output}: {e}"))?;
    match options {
        // PhotoRec runs hidden as our child, so the app must already be elevated.
        Some(options) => {
            let mut current = scan();
            if current.as_mut().is_some_and(Scan::running) {
                return Err("A scan is already running.".into());
            }
            *current = Some(Scan::start(&program, &device, &options, &output)?);
        }
        // TestDisk is menu driven, so it keeps its own window.
        None => run_elevated(&program, &format!("/log {device}"), &output)?,
    }
    Ok(output)
}

// ---- Hidden PhotoRec scan and what it has produced so far. ----

/// `partition_none` makes PhotoRec scan the whole drive; without it only the first
/// partition is searched.
///
/// PhotoRec reads a backslash inside quotes as an escape, which turned
/// \\.\PhysicalDrive0 into \.\PhysicalDrive0. Quote only paths that contain a space.
fn photorec_args(source: &str, options: &str, folder: &str) -> String {
    let source = if source.contains(' ') {
        format!("\"{source}\"")
    } else {
        source.to_string()
    };
    format!(r#"/log /d "{folder}\recup" /cmd {source} partition_none,{options},wholespace,search"#)
}

struct Scan {
    child: Child,
    folder: PathBuf,
    started: Instant,
    ended: Option<(u64, String)>,
}

impl Scan {
    fn start(program: &Path, source: &str, options: &str, folder: &str) -> Result<Self, String> {
        let mut command = Command::new(program);
        command.current_dir(folder);
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            command.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
            command.raw_arg(photorec_args(source, options, folder));
        }
        // A windowed app has no console handles to pass on, so give PhotoRec real ones.
        // Whatever it prints is kept, to explain a scan that fails.
        let printed = std::fs::File::create(Path::new(folder).join("photorec-output.txt"))
            .map_err(|e| e.to_string())?;
        command
            .stdin(Stdio::null())
            .stderr(printed.try_clone().map_err(|e| e.to_string())?)
            .stdout(printed);
        let child = command
            .spawn()
            .map_err(|e| format!("PhotoRec did not start: {e}"))?;
        Ok(Self {
            child,
            folder: folder.into(),
            started: Instant::now(),
            ended: None,
        })
    }

    /// Checks the process, remembering how and when it ended.
    fn running(&mut self) -> bool {
        if self.ended.is_none() {
            let message = match self.child.try_wait() {
                Ok(None) => return true,
                Ok(Some(status)) if status.success() => "Scan finished.".to_string(),
                Ok(Some(status)) => format!("PhotoRec stopped with an error ({status})."),
                Err(e) => format!("Lost track of PhotoRec: {e}"),
            };
            self.ended = Some((self.started.elapsed().as_secs(), message));
        }
        false
    }

    fn stop(&mut self) {
        if self.running() {
            let _ = self.child.kill();
            let _ = self.child.wait();
            self.ended = Some((self.started.elapsed().as_secs(), "Scan stopped.".into()));
        }
    }
}

static SCAN: Mutex<Option<Scan>> = Mutex::new(None);

fn scan() -> std::sync::MutexGuard<'static, Option<Scan>> {
    SCAN.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
}

#[derive(Serialize, Default)]
pub struct Found {
    files: u64,
    bytes: u64,
    by_type: BTreeMap<String, u64>,
    recent: Vec<String>,
}

/// Counts what PhotoRec has written into its recup.N folders.
fn count_found(folder: &Path) -> Found {
    let mut found = Found::default();
    let mut recent: Vec<(std::time::SystemTime, String)> = Vec::new();
    let subfolders = std::fs::read_dir(folder).into_iter().flatten().flatten();
    for dir in subfolders.filter(|d| d.file_name().to_string_lossy().starts_with("recup.")) {
        for file in std::fs::read_dir(dir.path())
            .into_iter()
            .flatten()
            .flatten()
        {
            let name = file.file_name().to_string_lossy().into_owned();
            let Ok(meta) = file.metadata() else { continue };
            if !meta.is_file() || name == "report.xml" {
                continue;
            }
            found.files += 1;
            found.bytes += meta.len();
            let kind = name
                .rsplit_once('.')
                .map_or("other", |(_, ext)| ext)
                .to_ascii_lowercase();
            *found.by_type.entry(kind).or_default() += 1;
            let when = meta.modified().unwrap_or(std::time::UNIX_EPOCH);
            recent.push((
                when,
                format!(r"{}\{name}", dir.file_name().to_string_lossy()),
            ));
            if recent.len() > 200 {
                recent.sort_by(|a, b| b.cmp(a));
                recent.truncate(20);
            }
        }
    }
    recent.sort_by(|a, b| b.cmp(a));
    found.recent = recent.into_iter().take(20).map(|(_, name)| name).collect();
    found
}

#[derive(Serialize)]
pub struct Status {
    running: bool,
    seconds: u64,
    message: String,
    folder: String,
    found: Found,
    log: Vec<String>,
}

#[tauri::command(async)]
pub fn scan_status() -> Option<Status> {
    // Release the lock before walking the folders, which can take a while.
    let (running, seconds, message, folder) = {
        let mut current = scan();
        let s = current.as_mut()?;
        let running = s.running();
        let (seconds, message) = s
            .ended
            .clone()
            .unwrap_or_else(|| (s.started.elapsed().as_secs(), "Scanning…".into()));
        (running, seconds, message, s.folder.clone())
    };
    let log = std::fs::read(folder.join("photorec.log")).unwrap_or_default();
    let log = String::from_utf8_lossy(&log[log.len().saturating_sub(4000)..]).into_owned();
    let lines: Vec<&str> = log.lines().filter(|l| !l.trim().is_empty()).collect();
    Some(Status {
        running,
        seconds,
        message,
        found: count_found(&folder),
        log: lines[lines.len().saturating_sub(12)..]
            .iter()
            .map(|l| l.to_string())
            .collect(),
        folder: folder.to_string_lossy().into_owned(),
    })
}

#[tauri::command(async)]
pub fn stop_scan() {
    if let Some(s) = scan().as_mut() {
        s.stop();
    }
}

#[tauri::command]
pub fn open_scan_folder() -> Result<(), String> {
    let folder = scan()
        .as_ref()
        .map(|s| s.folder.clone())
        .ok_or("No scan yet.")?;
    if crate::environment::is_winpe() {
        return Err(format!("The recovery environment has no Explorer. The recovered files are in {}.", folder.display()));
    }
    let root = std::env::var("SystemRoot").unwrap_or_else(|_| r"C:\Windows".into());
    Command::new(format!(r"{root}\explorer.exe"))
        .arg(folder)
        .spawn()
        .map(|_| ())
        .map_err(|e| e.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn drives() -> Value {
        json!([{"id": 0, "volumes": [{"letter": "C:"}]}, {"id": 1, "volumes": [{"letter": "D:"}]}])
    }

    /// Runs the bundled PhotoRec, hidden, against an image file instead of a drive.
    #[test]
    #[ignore = "needs the bundled PhotoRec and __COMPAT_LAYER=RunAsInvoker"]
    fn hidden_photorec_recovers_from_an_image() {
        let program = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join(r"..\..\tools\testdisk\testdisk-7.2\photorec_win.exe");
        verify(program.parent().unwrap(), "photorec_win.exe", TOOL_HASHES).unwrap();
        verify(program.parent().unwrap(), "testdisk_win.exe", TOOL_HASHES).unwrap();
        let dir = std::env::temp_dir().join(format!("dewako scan test {}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let png = include_bytes!("../icons/128x128.png");
        let mut image = vec![0u8; 8 << 20];
        image[4 << 20..(4 << 20) + png.len()].copy_from_slice(png);
        // MBR: one 1 MiB NTFS-type partition at sector 2048, as on a real disk.
        image[450] = 0x07;
        image[454..458].copy_from_slice(&2048u32.to_le_bytes());
        image[458..462].copy_from_slice(&2048u32.to_le_bytes());
        image[510..512].copy_from_slice(&[0x55, 0xAA]);
        let source = dir.join("test.img");
        std::fs::write(&source, image).unwrap();

        let folder = dir.to_str().unwrap();
        let mut running = Scan::start(
            &program,
            source.to_str().unwrap(),
            "fileopt,everything,disable,png,enable",
            folder,
        )
        .unwrap();
        while running.running() && running.started.elapsed().as_secs() < 60 {
            std::thread::sleep(std::time::Duration::from_millis(200));
        }
        let message = running.ended.clone().map(|(_, m)| m);
        running.stop();
        let found = count_found(&dir);
        let logged = dir.join("photorec.log").is_file();
        std::fs::remove_dir_all(&dir).unwrap();
        assert_eq!(message.as_deref(), Some("Scan finished."));
        assert!(logged);
        assert_eq!(found.files, 1);
        assert_eq!(found.by_type.get("png"), Some(&1));
    }

    #[test]
    fn changed_or_added_tool_files_are_refused() {
        let dir = std::env::temp_dir().join(format!("dewako hash test {}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("a.exe"), "abc").unwrap();
        // The published SHA-256 of "abc".
        let list = "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad  a.exe\r\n";
        let good = verify(&dir, "a.exe", list);
        std::fs::write(dir.join("planted.dll"), "x").unwrap();
        let added = verify(&dir, "a.exe", list);
        std::fs::remove_file(dir.join("planted.dll")).unwrap();
        std::fs::write(dir.join("a.exe"), "abd").unwrap();
        let changed = verify(&dir, "a.exe", list);
        std::fs::remove_dir_all(&dir).unwrap();
        assert!(good.is_ok());
        assert!(added.is_err());
        assert!(changed.is_err());
    }

    #[test]
    fn a_drive_path_is_passed_to_photorec_unquoted() {
        let args = photorec_args(
            r"\\.\PhysicalDrive0",
            "fileopt,everything,enable",
            r"D:\New folder\x",
        );
        assert!(args.contains(r" /cmd \\.\PhysicalDrive0 partition_none,fileopt"));
        assert!(args.contains(r#"/d "D:\New folder\x\recup""#));
    }

    #[test]
    fn a_volume_must_belong_to_the_chosen_drive() {
        let d = drives();
        assert_eq!(device_path(1, None, &d).unwrap(), r"\\.\PhysicalDrive1");
        assert_eq!(device_path(1, Some("D:"), &d).unwrap(), r"\\.\D:");
        assert!(device_path(1, Some("C:"), &d).is_err());
    }

    #[test]
    fn another_drive_is_allowed() {
        assert!(check_destination(0, r"d:\Recovered", &drives()).is_ok());
    }

    #[test]
    fn the_source_drive_is_refused() {
        assert!(check_destination(0, r"C:\Recovered", &drives()).is_err());
    }

    #[test]
    fn unknown_letters_and_network_paths_are_refused() {
        assert!(check_destination(0, r"Z:\x", &drives()).is_err());
        assert!(check_destination(0, r"\\server\share", &drives()).is_err());
        assert!(check_destination(0, "D:", &drives()).is_err());
    }

    #[test]
    fn only_listed_file_types_reach_the_command_line() {
        assert_eq!(fileopt(&[]).unwrap(), "fileopt,everything,enable");
        assert_eq!(
            fileopt(&["jpg".into()]).unwrap(),
            "fileopt,everything,disable,jpg,enable"
        );
        assert!(fileopt(&["jpg,search".into()]).is_err());
    }
}
