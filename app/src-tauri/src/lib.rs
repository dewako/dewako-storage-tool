//! Drive access and health scoring. Nothing here writes user data; the only
//! commands sent to a drive besides reads are start/abort of its own self-test.
mod imaging;
mod speedtest;
mod pdfreport;
mod clone;
mod bootfix;
mod disks;
mod protect;
mod details;
mod usbdb;
mod native;
mod fsformat;
mod ntfs;
mod volresize;
mod exfatresize;
mod fastcopy;
mod diskio;
#[cfg(windows)]
mod overlapped;
#[cfg(all(test, windows))]
mod gatecheck;
#[cfg(all(test, windows))]
mod iobench;
#[cfg(all(test, windows))]
mod ioring;
mod migrate;
mod journal;
mod partition;
mod recovery;
mod undelete;
mod storage;
/// Public for the `dsb` recovery console tool.
pub mod backup;
/// Public for `dsb` and the WinPE launcher: edition, data folder and recovery log.
pub mod environment;

/// The clone and partition engines for the native recovery GUI (`DewakoRecovery.exe`),
/// which runs where WebView2 cannot (WinPE). Requests and results are the same JSON
/// the app's screens send and receive, so every check in the engines applies unchanged.
pub mod ops {
    use serde_json::Value;

    /// Every disk with its partitions, read from the drivers.
    pub fn layout() -> Value {
        crate::disks::layout()
    }

    /// Starts a whole-disk clone; it runs on its own thread. `confirm` must be "ERASE".
    pub fn clone_start(source: u32, target: u32, target_id: String, confirm: String, new_id: bool, verify: bool, mode: &str) -> Result<(), String> {
        crate::clone::start_clone(source, target, target_id, confirm, new_id, verify, Some(mode.into()), None, None, None)
    }

    pub fn clone_status() -> Value {
        serde_json::to_value(crate::clone::clone_status()).unwrap_or(Value::Null)
    }

    pub fn clone_cancel() {
        crate::clone::cancel_clone()
    }

    /// A clone that was interrupted (its journal), if any.
    pub fn clone_interrupted() -> Value {
        serde_json::to_value(crate::clone::clone_interrupted()).unwrap_or(Value::Null)
    }

    /// One partition change, as the app's Partitions screen sends it:
    /// {action, disk, id, partition, offset, size_mb, fs, label, letter, style, confirm}.
    /// Blocks until done.
    pub fn partition_apply(request: Value) -> Result<(), String> {
        let r = serde_json::from_value(request).map_err(|e| format!("Bad request: {e}"))?;
        crate::partition::apply_partition(r)
    }

    /// Whether a layout's partition type is ordinary data; any other is protected.
    pub fn ordinary_partition(kind: &str) -> bool {
        crate::partition::ordinary(kind)
    }

    /// What the running partition change is doing: {"step", "seconds"}.
    pub fn partition_step() -> Option<Value> {
        crate::partition::partition_step()
    }

    /// exFAT resizes that were interrupted, each with its undo record.
    pub fn exfat_pending() -> Value {
        serde_json::to_value(crate::native::exfat_pending()).unwrap_or(Value::Null)
    }

    /// chkdsk on a drive letter: read-only, or repairing (refused in the recovery
    /// environment). Blocks until done.
    pub fn check_volume(letter: &str, repair: bool) -> Result<String, String> {
        crate::partition::check_volume(letter, repair)
    }

    /// The planner, for a queue of changes: the layout of a disk as `planner::VDisk`,
    /// which `plan_simulate` applies operations (`planner::Op`) to without writing.
    pub fn plan_base(disk: u32) -> Result<Value, String> {
        serde_json::to_value(crate::storage::engine::analyze_disk(disk)?.vdisk).map_err(|e| e.to_string())
    }

    pub fn plan_simulate(base: &Value, ops: &[Value]) -> Result<Value, String> {
        serde_json::to_value(crate::storage::planner::simulate(&parse(base)?, &parse::<Vec<_>>(&ops.into())?)).map_err(|e| e.to_string())
    }

    /// Where partitions can go on a planner layout: [offset, length] pairs.
    pub fn plan_free(layout: &Value) -> Vec<(u64, u64)> {
        parse(layout).map(|d| crate::storage::planner::free_regions(&d)).unwrap_or_default()
    }

    /// Grow a partition into the nearest free space after it, moving what is between.
    pub fn plan_extend(layout: &Value, key: &str) -> Result<Vec<Value>, String> {
        crate::storage::planner::extend_into_free(&parse(layout)?, key)?.iter().map(|o| serde_json::to_value(o).map_err(|e| e.to_string())).collect()
    }

    /// Move a partition to the far end of the free space after it, or the start of the
    /// free space before it.
    pub fn plan_move_to_edge(layout: &Value, key: &str, later: bool) -> Result<Value, String> {
        serde_json::to_value(crate::storage::planner::move_to_edge(&parse(layout)?, key, later)?).map_err(|e| e.to_string())
    }

    /// Starts a plan; it runs on its own thread. Everything is checked again first.
    pub fn plan_execute(disk: u32, id: String, ops: &[Value], confirm: String) -> Result<String, String> {
        crate::storage::engine::plan_execute(disk, id, parse(&ops.into())?, confirm)
    }

    pub fn plan_status() -> Value {
        serde_json::to_value(crate::storage::engine::plan_status()).unwrap_or(Value::Null)
    }

    pub fn plan_pause() {
        crate::storage::engine::plan_pause()
    }

    /// Interrupted plan steps: {record, assessment, active}.
    pub fn operations_open() -> Value {
        serde_json::to_value(crate::storage::engine::open_operations()).unwrap_or(Value::Null)
    }

    /// "resume" (runs on its own thread), "verify", "restore-entry" or "dismiss".
    pub fn operation_recover(id: String, action: String) -> Result<String, String> {
        crate::storage::engine::operation_recover(id, action)
    }

    /// In the recovery environment, brings the disks it started offline online write
    /// protected. Does nothing elsewhere. Returns what could not be done.
    pub fn mount_read_only() -> Vec<String> {
        #[cfg(windows)]
        if crate::environment::is_winpe() {
            let problems = crate::disks::mount_read_only();
            // Volumes and their letters appear a moment after the disk does.
            std::thread::sleep(std::time::Duration::from_millis(1500));
            return problems;
        }
        Vec::new()
    }

    /// Drive letters that must not be opened: their disk is not confirmed write-protected.
    pub fn hidden_letters() -> Vec<String> {
        #[cfg(windows)]
        return crate::disks::hidden_letters();
        #[cfg(not(windows))]
        Vec::new()
    }

    /// Removes a disk's write protection until restart. Ask the person first, about the
    /// device whose layout "instance" is passed here.
    pub fn allow_writing(disk: u32, instance: &str) -> Result<(), String> {
        #[cfg(windows)]
        return crate::disks::allow_writing(disk, instance);
        #[cfg(not(windows))]
        {
            let _ = (disk, instance);
            Err("Only Windows is supported so far.".into())
        }
    }

    /// Deleted files the file table of volume `letter` still names: {files: [{id, folder,
    /// name, size, condition}], warnings: [text]}. Only reads.
    pub fn undelete_scan(disk: u32, letter: &str) -> Result<Value, String> {
        serde_json::to_value(crate::undelete::undelete_scan(disk, format!("{letter}:"), String::new())?).map_err(|e| e.to_string())
    }

    /// Copies files of the last scan to `Dewako_Recovered` on volume `to`, which must be
    /// on another disk: {folder, saved, failed, stopped}. Blocks until done.
    pub fn undelete_recover(disk: u32, letter: &str, ids: Vec<u32>, to: &str) -> Result<Value, String> {
        // Checked before the folder is made, so nothing is ever written to the source disk.
        crate::recovery::destination(disk, &format!("{to}:\\"))?;
        let folder = format!("{to}:\\Dewako_Recovered");
        std::fs::create_dir_all(&folder).map_err(|e| format!("Could not create {folder}: {e}"))?;
        serde_json::to_value(crate::undelete::undelete_recover(disk, format!("{letter}:"), ids, folder)?).map_err(|e| e.to_string())
    }

    pub fn undelete_progress() -> (u32, u32) {
        crate::undelete::progress()
    }

    pub fn undelete_stop() {
        crate::undelete::stop()
    }

    fn parse<T: serde::de::DeserializeOwned>(v: &Value) -> Result<T, String> {
        serde_json::from_value(v.clone()).map_err(|e| format!("Bad request: {e}"))
    }

    /// Puts back what an interrupted exFAT resize changed.
    pub fn exfat_rollback(id: &str) -> Result<String, String> {
        crate::native::exfat_rollback(id)
    }
}

use serde::Serialize;
use serde_json::Value;
use std::process::Command;

#[derive(Serialize)]
struct Health {
    percent: u8,
    reasons: Vec<String>,
}

#[derive(Serialize)]
struct Smart {
    /// The drive's own answer. Behind a USB adapter Windows knows only the adapter's.
    identity: Identity,
    health: Health,
    temperature: Option<i64>,
    power_on_hours: Option<u64>,
    bytes_written: Option<u64>,
    attributes: Vec<Value>,
    passed: bool,
    self_test: SelfTest,
}

#[derive(Serialize)]
struct Identity {
    model: Option<String>,
    serial: Option<String>,
    firmware: Option<String>,
    /// Turns per minute; 0 for a solid state drive.
    rotation_rate: Option<u64>,
}

#[derive(Serialize)]
struct SelfTest {
    running: bool,
    remaining: Option<u64>,
    status: Option<String>,
    short_minutes: Option<u64>,
    extended_minutes: Option<u64>,
    log: Vec<TestEntry>,
}

#[derive(Serialize)]
struct TestEntry {
    kind: String,
    result: String,
    hours: Option<u64>,
}

fn self_test_info(j: &Value) -> SelfTest {
    let ata = &j["ata_smart_data"]["self_test"];
    let nvme = &j["nvme_self_test_log"];
    // ATA: high nibble 0xF means in progress. NVMe: non-zero current operation.
    let ata_running = ata["status"]["value"]
        .as_u64()
        .is_some_and(|v| v >> 4 == 0xF);
    let nvme_running = nvme["current_self_test_operation"]["value"]
        .as_u64()
        .is_some_and(|v| v != 0);
    let remaining = if ata_running {
        ata["status"]["remaining_percent"].as_u64()
    } else if nvme_running {
        nvme["current_self_test_completion_percent"]
            .as_u64()
            .map(|done| 100u64.saturating_sub(done))
    } else {
        None
    };

    let ata_log = &j["ata_smart_self_test_log"];
    let table = ata_log["extended"]["table"]
        .as_array()
        .or_else(|| ata_log["standard"]["table"].as_array())
        .or_else(|| nvme["table"].as_array());
    let text = |v: &Value| v["string"].as_str().unwrap_or("Unknown").to_string();
    let log = table
        .into_iter()
        .flatten()
        .map(|e| {
            let is_nvme = !e["self_test_code"].is_null();
            TestEntry {
                kind: text(if is_nvme {
                    &e["self_test_code"]
                } else {
                    &e["type"]
                }),
                result: text(if is_nvme {
                    &e["self_test_result"]
                } else {
                    &e["status"]
                }),
                hours: e[if is_nvme {
                    "power_on_hours"
                } else {
                    "lifetime_hours"
                }]
                .as_u64(),
            }
        })
        .collect();

    SelfTest {
        running: ata_running || nvme_running,
        remaining,
        status: ata["status"]["string"].as_str().map(String::from),
        short_minutes: ata["polling_minutes"]["short"].as_u64(),
        extended_minutes: ata["polling_minutes"]["extended"].as_u64(),
        log,
    }
}

/// Intel SATA SSDs report their wear only as this attribute, counting down from 100.
fn wearout_used(j: &Value) -> Option<i64> {
    j["ata_smart_attributes"]["table"]
        .as_array()?
        .iter()
        .find(|a| a["id"] == 233 && a["name"] == "Media_Wearout_Indicator")
        .and_then(|a| a["value"].as_i64())
        .map(|left| 100 - left)
}

/// Our own transparent rules, not any vendor's formula.
fn score(j: &Value) -> Health {
    let mut percent: i64 = 100;
    let mut reasons = Vec::new();
    let nvme = &j["nvme_smart_health_information_log"];

    if let Some(used) = j["endurance_used"]["current_percent"]
        .as_i64()
        .or_else(|| nvme["percentage_used"].as_i64())
        .or_else(|| wearout_used(j))
    {
        percent -= used.clamp(0, 100);
        if used > 0 {
            reasons.push(format!("{used}% of rated write endurance used"));
        }
    }

    for a in j["ata_smart_attributes"]["table"]
        .as_array()
        .into_iter()
        .flatten()
    {
        let raw = a["raw"]["value"].as_i64().unwrap_or(0);
        let (label, base) = match a["id"].as_u64() {
            Some(5) => ("reallocated sectors", 5),
            Some(197) => ("pending sectors", 10),
            Some(198) => ("uncorrectable sectors", 10),
            _ => continue,
        };
        if raw > 0 {
            percent -= (base + raw.min(100) / 2).min(50);
            reasons.push(format!("{raw} {label}"));
        }
    }

    if let Some(errors) = nvme["media_errors"].as_i64().filter(|e| *e > 0) {
        percent -= 20;
        reasons.push(format!("{errors} media errors"));
    }
    if let (Some(spare), Some(limit)) = (
        nvme["available_spare"].as_i64(),
        nvme["available_spare_threshold"].as_i64(),
    ) {
        if spare < limit {
            percent = percent.min(20);
            reasons.push(format!(
                "spare capacity {spare}% is below the {limit}% limit"
            ));
        }
    }
    if nvme["critical_warning"].as_i64().unwrap_or(0) != 0 {
        percent = percent.min(30);
        reasons.push("the drive reports a critical warning".into());
    }
    if j["smart_status"]["passed"].as_bool() == Some(false) {
        percent = percent.min(10);
        reasons.push("the drive reports that it is failing".into());
    }

    Health {
        percent: percent.clamp(0, 100) as u8,
        reasons,
    }
}

fn parse_smart(j: &Value) -> Result<Smart, String> {
    // Without a verdict from the drive there is nothing to score.
    if j["smart_status"]["passed"].as_bool().is_none() {
        let message = j["smartctl"]["messages"][0]["string"]
            .as_str()
            .unwrap_or("The drive returned no SMART data.");
        return Err(message.to_string());
    }
    let attributes = j["ata_smart_attributes"]["table"]
        .as_array()
        .cloned()
        .unwrap_or_default();
    let block = j["logical_block_size"].as_u64().unwrap_or(512);
    let bytes_written = j["nvme_smart_health_information_log"]["data_units_written"]
        .as_u64()
        .map(|units| units.saturating_mul(512_000))
        .or_else(|| {
            attributes
                .iter()
                .find(|a| a["id"] == 241 && a["name"].as_str().is_some_and(|n| n.contains("LBAs")))
                .and_then(|a| a["raw"]["value"].as_u64())
                .map(|lbas| lbas.saturating_mul(block))
        });
    let text = |key: &str| j[key].as_str().map(str::trim).filter(|s| !s.is_empty()).map(String::from);
    Ok(Smart {
        identity: Identity {
            model: text("model_name"),
            serial: text("serial_number"),
            firmware: text("firmware_version"),
            rotation_rate: j["rotation_rate"].as_u64(),
        },
        health: score(j),
        temperature: j["temperature"]["current"].as_i64(),
        power_on_hours: j["power_on_time"]["hours"].as_u64(),
        bytes_written,
        attributes,
        passed: j["smart_status"]["passed"].as_bool().unwrap_or(false),
        self_test: self_test_info(j),
    })
}

/// Runs a program without flashing a console window.
fn run_hidden(program: &str, args: &[&str]) -> Result<std::process::Output, String> {
    hidden(program, args).output().map_err(|e| format!("Could not run {program}: {e}"))
}

fn hidden(program: &str, args: &[&str]) -> Command {
    let mut command = Command::new(program);
    command.args(args);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        command.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
    }
    command
}

const NO_ANSWER: &str = "The drive did not answer in time. Unplug a USB drive and plug it in again before trying once more.";

/// As `run_hidden`, but gives up after `limit`: an adapter sent a command it does not
/// know can leave smartctl waiting for ever.
fn run_limited(program: &str, args: &[&str], limit: std::time::Duration) -> Result<std::process::Output, String> {
    use std::io::Read;
    use std::process::Stdio;
    let mut child = hidden(program, args)
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|e| format!("Could not run {program}: {e}"))?;
    let mut pipe = child.stdout.take().ok_or("No output pipe.")?;
    let (send, receive) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let mut stdout = Vec::new();
        let _ = send.send(pipe.read_to_end(&mut stdout).map(|_| stdout));
    });
    match receive.recv_timeout(limit) {
        Ok(stdout) => Ok(std::process::Output {
            stdout: stdout.map_err(|e| format!("Could not read from {program}: {e}"))?,
            status: child.wait().map_err(|e| format!("Could not run {program}: {e}"))?,
            stderr: Vec::new(),
        }),
        // Not waited for: a process stuck in the driver ends only when the driver lets go.
        Err(_) => {
            let _ = child.kill();
            Err(NO_ANSWER.into())
        }
    }
}

#[cfg(windows)]
#[link(name = "kernel32")]
unsafe extern "system" {
    safe fn GetLogicalDrives() -> u32;
    fn SetThreadExecutionState(flags: u32) -> u32;
}

/// The user's name for a disk, from Settings; an empty name goes back to the drive's own.
#[tauri::command]
fn set_nickname(id: u32, name: String) {
    disks::set_nickname(id, &name);
}

/// Stops Windows sleeping while a long job runs. The request belongs to the thread that makes
/// it, so one thread makes every request and lives for as long as the app.
#[tauri::command]
fn keep_awake(on: bool) {
    #[cfg(windows)]
    {
        use std::sync::mpsc::{Sender, channel};
        static THREAD: std::sync::Mutex<Option<Sender<bool>>> = std::sync::Mutex::new(None);
        let Ok(mut sender) = THREAD.lock() else { return };
        let tx = sender.get_or_insert_with(|| {
            let (tx, rx) = channel::<bool>();
            std::thread::spawn(move || {
                for stay in rx {
                    // ES_CONTINUOUS, with ES_SYSTEM_REQUIRED while a job is running.
                    unsafe { SetThreadExecutionState(if stay { 0x8000_0001 } else { 0x8000_0000 }) };
                }
            });
            tx
        });
        let _ = tx.send(on);
    }
    #[cfg(not(windows))]
    let _ = on;
}

const LOGO_LIMIT: u64 = 150_000;

fn base64(bytes: &[u8]) -> String {
    const SET: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(bytes.len().div_ceil(3) * 4);
    for chunk in bytes.chunks(3) {
        let n = chunk.iter().enumerate().fold(0u32, |n, (i, b)| n | (*b as u32) << (16 - 8 * i));
        for i in 0..4 {
            out.push(if i <= chunk.len() { SET[((n >> (18 - 6 * i)) & 63) as usize] as char } else { '=' });
        }
    }
    out
}

/// A small picture chosen for the drive reports, as a data address the report can hold.
#[tauri::command]
fn read_logo(path: String) -> Result<String, String> {
    let p = std::path::Path::new(&path);
    let kind = match p.extension().and_then(|e| e.to_str()).map(str::to_ascii_lowercase).as_deref() {
        Some("png") => "png",
        Some("jpg" | "jpeg") => "jpeg",
        Some("gif") => "gif",
        Some("webp") => "webp",
        Some("svg") => "svg+xml",
        _ => return Err("Choose a PNG, JPEG, GIF, WebP or SVG picture.".into()),
    };
    if std::fs::metadata(p).map_err(|e| format!("Could not open the picture: {e}"))?.len() > LOGO_LIMIT {
        return Err("That picture is larger than 150 KB. Choose a smaller one.".into());
    }
    let bytes = std::fs::read(p).map_err(|e| format!("Could not read the picture: {e}"))?;
    Ok(format!("data:image/{kind};base64,{}", base64(&bytes)))
}

/// Whether smartmontools is installed, and which version, for the Settings tab.
#[tauri::command(async)]
fn tools_status() -> Value {
    match smartctl(&["-V"]) {
        Ok(out) => {
            let first = String::from_utf8_lossy(&out.stdout).lines().next().unwrap_or("").trim().to_string();
            serde_json::json!({ "installed": true, "version": first })
        }
        Err(e) => serde_json::json!({ "installed": false, "version": e }),
    }
}

/// Whether closing the window is held back while a long job runs. It is only a question to
/// the user: the window closes at once when it is false, with no help from the page.
static HOLD_CLOSE: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

#[tauri::command]
fn hold_close(on: bool) {
    HOLD_CLOSE.store(on, std::sync::atomic::Ordering::SeqCst);
}

/// Whether closing the window only hides it, leaving the app in the notification area.
static TRAY_MODE: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

fn show_main(app: &tauri::AppHandle) {
    use tauri::Manager;
    if let Some(window) = app.get_webview_window("main") {
        let _ = window.show();
        let _ = window.unminimize();
        let _ = window.set_focus();
    }
}

/// Puts the app's icon in the notification area, or takes it away. While it is there, closing
/// the window hides it and the app goes on watching the drives.
#[tauri::command]
fn set_tray(app: tauri::AppHandle, on: bool) -> Result<(), String> {
    use tauri::menu::{Menu, MenuItem};
    use tauri::tray::{MouseButton, MouseButtonState, TrayIconBuilder, TrayIconEvent};
    if !on {
        TRAY_MODE.store(false, std::sync::atomic::Ordering::SeqCst);
        let _ = app.remove_tray_by_id("main");
        return Ok(());
    }
    if app.tray_by_id("main").is_none() {
        let open = MenuItem::with_id(&app, "open", "Open Dewako Storage Suite", true, None::<&str>).map_err(|e| e.to_string())?;
        let quit = MenuItem::with_id(&app, "quit", "Quit", true, None::<&str>).map_err(|e| e.to_string())?;
        let menu = Menu::with_items(&app, &[&open, &quit]).map_err(|e| e.to_string())?;
        let mut tray = TrayIconBuilder::with_id("main")
            .tooltip("Dewako Storage Suite")
            .menu(&menu)
            .show_menu_on_left_click(false)
            .on_menu_event(|app, event| match event.id.as_ref() {
                "open" => show_main(app),
                "quit" => {
                    if HOLD_CLOSE.load(std::sync::atomic::Ordering::SeqCst) {
                        // A job is running: the window asks before anything is stopped.
                        use tauri::Emitter;
                        show_main(app);
                        let _ = app.emit("close-held", ());
                    } else {
                        app.exit(0);
                    }
                }
                _ => {}
            })
            .on_tray_icon_event(|tray, event| {
                if let TrayIconEvent::Click { button: MouseButton::Left, button_state: MouseButtonState::Up, .. } = event {
                    show_main(tray.app_handle());
                }
            });
        if let Some(icon) = app.default_window_icon() {
            tray = tray.icon(icon.clone());
        }
        tray.build(&app).map_err(|e| e.to_string())?;
    }
    TRAY_MODE.store(true, std::sync::atomic::Ordering::SeqCst);
    Ok(())
}

/// Whether the program was started with `--tray`, which keeps its window hidden at first.
#[tauri::command]
fn launched_hidden() -> bool {
    std::env::args().any(|a| a == "--tray")
}

#[tauri::command]
fn show_window(app: tauri::AppHandle) {
    show_main(&app);
}

const RUN_KEY: &str = r"HKCU\Software\Microsoft\Windows\CurrentVersion\Run";
const RUN_VALUE: &str = "Dewako Storage Suite";

fn reg(args: &[&str]) -> Result<std::process::Output, String> {
    let root = std::env::var("SystemRoot").unwrap_or_else(|_| r"C:\Windows".into());
    run_hidden(&format!(r"{root}\System32\reg.exe"), args)
}

/// Whether Windows starts the app when the user signs in.
#[tauri::command]
fn autostart_get() -> bool {
    reg(&["query", RUN_KEY, "/v", RUN_VALUE]).is_ok_and(|out| out.status.success())
}

/// Starts the app, with its window hidden, when this user signs in; or stops doing so. Only this
/// user's own list is changed.
#[tauri::command]
fn autostart_set(on: bool) -> Result<(), String> {
    let out = if on {
        let exe = std::env::current_exe().map_err(|e| e.to_string())?;
        let command = format!("\"{}\" --tray", exe.display());
        reg(&["add", RUN_KEY, "/v", RUN_VALUE, "/t", "REG_SZ", "/d", &command, "/f"])?
    } else {
        // Already absent is the same as done.
        if !autostart_get() {
            return Ok(());
        }
        reg(&["delete", RUN_KEY, "/v", RUN_VALUE, "/f"])?
    };
    out.status.success().then_some(()).ok_or_else(|| "Windows did not change the startup list.".to_string())
}

/// Closes the app after the user said yes to the question the held-back close raised.
#[tauri::command]
fn quit_app(app: tauri::AppHandle) {
    app.exit(0);
}

const SETTINGS_FILE_LIMIT: u64 = 256 * 1024;

fn json_path(path: &str) -> Result<&std::path::Path, String> {
    let p = std::path::Path::new(path);
    if p.extension().is_some_and(|e| e.eq_ignore_ascii_case("json")) { Ok(p) } else { Err("Use a .json file.".into()) }
}

/// Writes the exported settings to the .json file the user picked.
#[tauri::command]
fn save_text_file(path: String, text: String) -> Result<(), String> {
    if text.len() as u64 > SETTINGS_FILE_LIMIT {
        return Err("That is too large to be settings.".into());
    }
    std::fs::write(json_path(&path)?, text).map_err(|e| format!("Could not save the file: {e}"))
}

/// Reads settings from the .json file the user picked.
#[tauri::command]
fn read_text_file(path: String) -> Result<String, String> {
    let p = json_path(&path)?;
    if std::fs::metadata(p).map_err(|e| format!("Could not open the file: {e}"))?.len() > SETTINGS_FILE_LIMIT {
        return Err("That is too large to be settings.".into());
    }
    std::fs::read_to_string(p).map_err(|e| format!("Could not read the file: {e}"))
}

/// Which physical disks and drive letters exist right now, one bit each. It is cheap
/// enough to ask several times a second, and needs no administrator rights.
#[tauri::command(async)]
fn drive_signature() -> (u32, u32) {
    #[cfg(windows)]
    {
        // Looks the names up without opening any disk: opening a shaky USB drive twice a
        // second adds to what it has to answer.
        let disks = disks::sys::disk_numbers(32).into_iter().fold(0, |bits, n| bits | (1u32 << n));
        // A removed disk's number can be reused, by a drive behind a different bridge.
        if let Ok(mut m) = PASS_THROUGH.lock() {
            m.retain(|n, _| disks & (1u32 << n) != 0);
        }
        disks::keep_own_names(|n| disks & (1u32 << n) != 0);
        (disks, GetLogicalDrives())
    }
    #[cfg(not(windows))]
    (0, 0)
}

/// Read from the drivers, so a stalled drive cannot hold the list up.
#[tauri::command(async)]
fn list_drives() -> Result<Value, String> {
    if !cfg!(windows) {
        return Err("Only Windows is supported so far.".into());
    }
    Ok(disks::drives())
}

/// Everything the drive says about itself, for the Information screen.
#[tauri::command(async)]
fn drive_details(id: u32) -> Result<Vec<details::Section>, String> {
    #[cfg(windows)]
    {
        let drives = disks::drives();
        let facts = drives.as_array().into_iter().flatten().find(|d| d["id"] == id)
            .ok_or("This drive is no longer connected.")?;
        let known = PASS_THROUGH.lock().map(|m| m.get(&id).cloned()).unwrap_or(None);
        Ok(details::read(id, facts["bus"].as_str().unwrap_or(""), facts, known.as_deref()))
    }
    #[cfg(not(windows))]
    {
        let _ = id;
        Err("Only Windows is supported so far.".into())
    }
}

fn smartctl(args: &[&str]) -> Result<std::process::Output, String> {
    // Only the standard install folder is trusted, never PATH.
    let programs = std::env::var("ProgramFiles").unwrap_or_else(|_| r"C:\Program Files".into());
    let smartctl = format!(r"{programs}\smartmontools\bin\smartctl.exe");
    if !std::path::Path::new(&smartctl).exists() {
        return Err("smartmontools is not installed.".into());
    }
    run_limited(&smartctl, args, std::time::Duration::from_secs(40))
}

/// `quiet` is the read made without being asked: a USB drive then gets only one query, its
/// own chip's or else the standard SATA one, because wrong ones can reset some adapters.
#[tauri::command(async)]
fn read_smart(id: u32, quiet: Option<bool>) -> Result<Smart, String> {
    let device = format!("/dev/pd{id}");
    let known = PASS_THROUGH.lock().map(|m| m.get(&id).cloned()).unwrap_or(None);
    if known.is_some() {
        return smart_with(&device, known.as_deref());
    }
    let remember = |kind: &str| {
        if let Ok(mut m) = PASS_THROUGH.lock() {
            m.insert(id, kind.to_string());
        }
    };
    match crate::disks::bus_of(id) {
        // SD and MMC cards have no SMART, and card readers pass none through.
        Some(bus) if no_smart_bus(bus) => Err(CARD_READER.into()),
        // Many card readers present themselves as SCSI disks, and only their name says so.
        Some("SCSI") if crate::disks::model_of(id).is_some_and(|m| is_card_reader(&m)) => Err(CARD_READER.into()),
        // A USB enclosure answers only when told which bridge chip passes the command on.
        // smartctl's own guess comes last: on a JMS578 it takes a SATA disk for an NVMe one.
        Some("USB") => {
            #[cfg(windows)]
            let listed = details::usb_id(id).map(|(vendor, product)| usbdb::installed_types(vendor, product)).unwrap_or_default();
            #[cfg(not(windows))]
            let listed: Vec<String> = Vec::new();
            let kinds = usb_kinds(&listed);
            // Unasked, a listed enclosure is asked at most twice: the standard way, then its own.
            let kinds = if quiet == Some(true) { &kinds[..kinds.len().min(if listed.is_empty() { 1 } else { 2 })] } else { &kinds[..] };
            for &kind in kinds {
                match smart_with(&device, Some(kind)) {
                    Ok(smart) => {
                        remember(kind);
                        // Every screen then shows the drive, not its adapter.
                        crate::disks::set_own_name(id, smart.identity.model.as_deref().unwrap_or(""));
                        return Ok(smart);
                    }
                    // Nothing more is sent to an adapter that has stopped answering.
                    Err(e) if e == NO_ANSWER => return Err(e),
                    Err(_) => {}
                }
            }
            if quiet == Some(true) {
                return Err("This USB drive did not answer the health query.".into());
            }
            let failed = format!("The USB enclosure did not pass the health data on, with any of the bridge types tried ({}). Many USB card readers and some enclosures cannot.", kinds.join(", "));
            // For a listed enclosure there is nothing left to guess.
            if !listed.is_empty() {
                return Err(failed);
            }
            smart_with(&device, None).map_err(|first| format!("{first} {failed}"))
        }
        Some("RAID") => smart_with(&device, None).map_err(|first| format!("{first} This disk is a RAID volume: the health of the drives in it is read with the RAID controller's own tool.")),
        _ => smart_with(&device, None),
    }
}

const CARD_READER: &str = "Health unavailable: memory cards (SD, microSD, MMC) and card readers do not report SMART data. Use the speed test, or a full surface check, to judge a card.";

/// The bridge types smartctl knows for USB enclosures, most common first
/// (SAT covers most SATA and many NVMe bridges; the rest are named chips).
const USB_BRIDGES: &[&str] = &["sat", "sat,12", "sntjmicron", "sntasmedia", "sntrealtek", "usbjmicron", "usbsunplus", "usbcypress", "usbprolific"];

/// The query types to try on a USB drive, standard SATA pass-through first: it is harmless
/// to an adapter that lacks it, and a chip's own type from smartmontools' database can be
/// wrong for the drive inside (a JMicron chip that carries NVMe or SATA). Then the types the
/// database lists for the enclosure, or every type when it lists none.
fn usb_kinds(listed: &[String]) -> Vec<&str> {
    let mut kinds = vec![USB_BRIDGES[0]];
    kinds.extend(listed.iter().map(String::as_str));
    if listed.is_empty() {
        kinds.extend(&USB_BRIDGES[1..]);
    }
    let mut seen = Vec::new();
    kinds.retain(|k| !seen.contains(k) && { seen.push(*k); true });
    kinds
}

/// The bridge type that worked for each disk, so self-tests use it too.
static PASS_THROUGH: std::sync::Mutex<std::collections::BTreeMap<u32, String>> = std::sync::Mutex::new(std::collections::BTreeMap::new());

fn is_card_reader(model: &str) -> bool {
    let m = model.to_ascii_lowercase();
    ["card", "sd/mmc", "sdxc", "sdhc", "memory stick", "multi-reader", "multireader"].iter().any(|k| m.contains(k))
}

fn no_smart_bus(bus: &str) -> bool {
    matches!(bus, "SD" | "MMC")
}

fn smart_with(device: &str, kind: Option<&str>) -> Result<Smart, String> {
    let mut args = vec!["-j", "-x"];
    if let Some(kind) = kind {
        args.extend(["-d", kind]);
    }
    args.push(device);
    let out = smartctl(&args)?;
    let json: Value = serde_json::from_slice(&out.stdout)
        .map_err(|e| format!("Unreadable smartctl output: {e}"))?;
    parse_smart(&json)
}

fn self_test_args(action: &str) -> Result<&'static [&'static str], String> {
    match action {
        "short" => Ok(&["-t", "short"]),
        "long" => Ok(&["-t", "long"]),
        "abort" => Ok(&["-X"]),
        _ => Err(format!("Unknown self-test action: {action}")),
    }
}

#[tauri::command(async)]
fn self_test(id: u32, action: String) -> Result<(), String> {
    let device = format!("/dev/pd{id}");
    let mut args = vec!["-j"];
    args.extend_from_slice(self_test_args(&action)?);
    // Through the same USB bridge type that read the drive's health.
    let known = PASS_THROUGH.lock().map(|m| m.get(&id).cloned()).unwrap_or(None);
    if let Some(kind) = &known {
        args.extend(["-d", kind]);
    }
    args.push(&device);
    let out = smartctl(&args)?;
    // smartctl exit bits 0-2: bad command line, open failed, drive command failed.
    if out.status.code().is_none_or(|code| code & 0b111 != 0) {
        let json: Value = serde_json::from_slice(&out.stdout).unwrap_or_default();
        return Err(json["smartctl"]["messages"][0]["string"]
            .as_str()
            .unwrap_or("The drive refused the command. Try running as administrator.")
            .to_string());
    }
    Ok(())
}

/// Writes a drive report to the file the user picked. Only .html is accepted.
#[tauri::command]
fn save_report(path: String, html: String) -> Result<(), String> {
    let is_html = std::path::Path::new(&path)
        .extension()
        .is_some_and(|e| e.eq_ignore_ascii_case("html"));
    if !is_html {
        return Err("Save the report as an .html file.".into());
    }
    std::fs::write(&path, html).map_err(|e| format!("Could not save the report: {e}"))
}

/// Keeps the window inside the screen's work area (above the taskbar), centred, so it
/// is never taller than a small or highly scaled screen.
fn fit_to_screen(app: &tauri::App) {
    use tauri::Manager;
    let Some(window) = app.get_webview_window("main") else { return };
    let Ok(Some(monitor)) = window.current_monitor().or_else(|_| window.primary_monitor()) else { return };
    let area = monitor.work_area();
    let scale = monitor.scale_factor();
    let width = (1200.0 * scale).min(f64::from(area.size.width) * 0.95);
    let height = (760.0 * scale).min(f64::from(area.size.height) * 0.92);
    let _ = window.set_size(tauri::PhysicalSize::new(width as u32, height as u32));
    let _ = window.set_position(tauri::PhysicalPosition::new(
        area.position.x + ((f64::from(area.size.width) - width) / 2.0) as i32,
        area.position.y + ((f64::from(area.size.height) - height) / 2.0) as i32,
    ));
}

/// The product, version and where it runs, for the title bar and About.
#[tauri::command]
fn app_identity() -> Value {
    serde_json::json!({
        "product": environment::PRODUCT,
        "version": environment::VERSION,
        "edition": environment::edition(),
        "winpe": environment::is_winpe(),
        "data_dir": environment::data_dir().map(|p| p.display().to_string()).map_err(|e| e),
    })
}

/// Windows installations and EFI system partitions on this computer's other volumes.
/// Reads only.
#[tauri::command(async)]
fn offline_windows() -> Value {
    recovery_overview()["windows"].take()
}

/// For the WinPE launcher: every disk with its partitions, and the Windows installations
/// and EFI system partitions found on them. Reads only.
pub fn recovery_overview() -> Value {
    let layout = disks::layout();
    let windows = offline_windows_in(&layout);
    serde_json::json!({ "disks": layout, "windows": windows })
}

fn offline_windows_in(layout: &Value) -> Value {
    let mut roots = Vec::new();
    let mut esps = Vec::new();
    for d in layout.as_array().into_iter().flatten() {
        for p in d["partitions"].as_array().into_iter().flatten() {
            let volume = p["volume"].as_str().unwrap_or("");
            if volume.is_empty() {
                continue;
            }
            let root = match p["letter"].as_str() {
                Some(l) if !l.is_empty() => format!(r"{l}:\"),
                _ => volume.to_string(),
            };
            if p["type"] == "System" {
                let mut e = environment::esp_contents(&root);
                e["disk"] = d["number"].clone();
                e["partition"] = p["number"].clone();
                esps.push(e);
            } else {
                roots.push(root);
            }
        }
    }
    serde_json::json!({ "installations": environment::offline_windows(&roots), "efi_system_partitions": esps })
}

#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    tauri::Builder::default()
        .plugin(tauri_plugin_dialog::init())
        .plugin(tauri_plugin_notification::init())
        .plugin(tauri_plugin_opener::init())
        .on_window_event(|window, event| {
            use tauri::Emitter;
            if let tauri::WindowEvent::CloseRequested { api, .. } = event {
                if TRAY_MODE.load(std::sync::atomic::Ordering::SeqCst) {
                    api.prevent_close();
                    let _ = window.hide();
                } else if HOLD_CLOSE.load(std::sync::atomic::Ordering::SeqCst) {
                    api.prevent_close();
                    let _ = window.emit("close-held", ());
                }
            }
        })
        .setup(|app| {
            fit_to_screen(app);
            if launched_hidden() {
                use tauri::Manager;
                if let Some(window) = app.get_webview_window("main") {
                    let _ = window.hide();
                }
            }
            environment::log("session-start", serde_json::json!({ "program": "app", "facts": environment::session_facts() }));
            Ok(())
        })
        .on_window_event(|window, event| match event {
            // Closing while a clone writes would leave the target half copied: the window
            // stays, and the Clone screen says why.
            tauri::WindowEvent::CloseRequested { api, .. } if clone::running() => {
                api.prevent_close();
                use tauri::Emitter;
                let _ = window.emit("clone-blocks-close", ());
            }
            // A hidden scan must not outlive the app.
            tauri::WindowEvent::Destroyed => recovery::stop_scan(),
            _ => {}
        })
        .invoke_handler(tauri::generate_handler![
            app_identity,
            offline_windows,
            backup::engine::backup_job,
            backup::engine::backup_job_cancel,
            backup::engine::backup_interrupted,
            backup::engine::backup_forget,
            backup::engine::backup_disks,
            backup::engine::backup_capabilities,
            backup::engine::backup_estimate,
            backup::engine::backup_destination,
            backup::engine::backup_password_strength,
            backup::engine::backup_new_recovery_key,
            backup::engine::backup_save_text,
            backup::engine::backup_start,
            backup::engine::backup_resume,
            backup::engine::backup_benchmark,
            backup::engine::archive_open,
            backup::engine::archive_unlock,
            backup::engine::archive_lock,
            backup::engine::archive_validate,
            backup::engine::archive_export_metadata,
            backup::engine::archive_files,
            backup::engine::archive_extract,
            backup::engine::archive_salvage,
            backup::engine::archive_mount,
            backup::engine::archive_browse,
            backup::engine::archive_copy_out,
            backup::engine::archive_unmount,
            backup::engine::archive_mounted,
            backup::engine::restore_plan,
            backup::engine::restore_start,
            backup::engine::restore_resume,
            backup::engine::restore_test,
            backup::engine::restore_targets,
            storage::engine::storage_analyze,
            storage::engine::storage_capabilities,
            storage::engine::plan_simulate,
            storage::engine::plan_validate,
            storage::engine::plan_execute,
            storage::engine::plan_status,
            storage::engine::plan_pause,
            storage::engine::operations_open,
            storage::engine::operation_recover,
            storage::engine::operations_history,
            list_drives,
            drive_signature,
            read_smart,
            drive_details,
            self_test,
            save_report,
            set_nickname,
            keep_awake,
            hold_close,
            set_tray,
            launched_hidden,
            show_window,
            autostart_get,
            autostart_set,
            read_logo,
            tools_status,
            quit_app,
            save_text_file,
            read_text_file,
            recovery::start_recovery,
            recovery::scan_status,
            recovery::stop_scan,
            recovery::open_scan_folder,
            imaging::start_image,
            imaging::image_status,
            imaging::cancel_image,
            imaging::read_sector,
            disks::fast_disks,
            clone::start_clone,
            clone::start_partition_clone,
            clone::clone_status,
            clone::cancel_clone,
            clone::clone_interrupted,
            partition::disk_layout,
            partition::apply_partition,
            partition::partition_step,
            partition::partition_tool,
            partition::exfat_pending,
            partition::exfat_rollback,
            speedtest::start_speed_test,
            speedtest::speed_test_status,
            speedtest::stop_speed_test,
            pdfreport::save_speed_pdf,
            imaging::start_surface,
            imaging::surface_status,
            imaging::cancel_surface,
            imaging::restart_as_admin,
            imaging::is_admin,
            undelete::undelete_scan,
            undelete::undelete_recover
        ])
        .run(tauri::generate_context!())
        .expect("error while running tauri application");
}

#[cfg(test)]
mod tests {

    #[test]
    fn card_readers_and_memory_cards_have_no_smart() {
        assert!(no_smart_bus("SD") && no_smart_bus("MMC"));
        assert!(!no_smart_bus("USB") && !no_smart_bus("NVMe"));
        assert!(is_card_reader("Realtek PCIE CardReader") && is_card_reader("Generic- SD/MMC") && !is_card_reader("ST2000LM007"));
        assert!(USB_BRIDGES[0] == "sat" && USB_BRIDGES.contains(&"sntjmicron"));
    }

    /// Reads every connected disk's health, read-only, through the bridge fallback:
    /// `cargo test real_smart_all -- --ignored --nocapture` (as administrator).
    #[test]
    #[ignore]
    fn real_smart_all() {
        for n in 0..8 {
            let Some(bus) = crate::disks::bus_of(n) else { continue };
            match read_smart(n, None) {
                Ok(s) => println!("disk {n} {bus}: {:?} serial {:?} firmware {:?} passed={} temp={:?} via {:?}", s.identity.model, s.identity.serial, s.identity.firmware, s.passed, s.temperature, PASS_THROUGH.lock().unwrap().get(&n)),
                Err(e) => println!("disk {n} {bus}: {e}"),
            }
        }
        // What the other screens are given after the reads.
        for d in crate::disks::list().as_array().into_iter().flatten() {
            println!("layout disk {} {:?}", d["number"], d["model"]);
        }
        for d in crate::disks::drives().as_array().into_iter().flatten() {
            println!("drives disk {} {:?}", d["id"], d["name"]);
        }
    }

    use super::*;
    use serde_json::json;

    #[test]
    fn pictures_are_encoded_for_reports() {
        assert_eq!(base64(b""), "");
        assert_eq!(base64(b"M"), "TQ==");
        assert_eq!(base64(b"Ma"), "TWE=");
        assert_eq!(base64(b"Man"), "TWFu");
        assert_eq!(base64(b"Many hands"), "TWFueSBoYW5kcw==");
    }

    #[test]
    fn a_listed_enclosure_is_asked_the_standard_way_then_its_own() {
        assert_eq!(usb_kinds(&["sntrealtek".into(), "sat".into()]), ["sat", "sntrealtek"]);
        assert_eq!(usb_kinds(&["sat".into()]), ["sat"]);
        assert_eq!(usb_kinds(&[]), USB_BRIDGES);
    }

    #[cfg(windows)]
    #[test]
    fn a_program_that_does_not_answer_is_given_up_on() {
        let started = std::time::Instant::now();
        let ping = run_limited("ping", &["-n", "20", "127.0.0.1"], std::time::Duration::from_millis(300));
        assert_eq!(ping.unwrap_err(), NO_ANSWER);
        assert!(started.elapsed().as_secs() < 10);
        let echo = run_limited("cmd", &["/c", "echo hi"], std::time::Duration::from_secs(20)).unwrap();
        assert!(echo.status.success() && echo.stdout.starts_with(b"hi"));
    }

    #[test]
    fn a_drive_names_itself() {
        let j = json!({"smart_status": {"passed": true}, "model_name": "INTEL SSD", "serial_number": "ABC123",
            "firmware_version": "D201", "rotation_rate": 0});
        let identity = parse_smart(&j).unwrap().identity;
        assert_eq!(identity.model.as_deref(), Some("INTEL SSD"));
        assert_eq!(identity.serial.as_deref(), Some("ABC123"));
        assert_eq!(identity.firmware.as_deref(), Some("D201"));
        assert_eq!(identity.rotation_rate, Some(0));
    }

    #[test]
    fn intel_wearout_counts_as_endurance_used() {
        let j = json!({"smart_status": {"passed": true}, "ata_smart_attributes": {"table": [
            {"id": 233, "name": "Media_Wearout_Indicator", "value": 76, "raw": {"value": 0}}]}});
        assert_eq!(score(&j).percent, 76);
    }

    #[test]
    fn running_self_test_is_detected() {
        let t = self_test_info(&json!({"ata_smart_data": {"self_test": {
            "status": {"value": 249, "remaining_percent": 90}
        }}}));
        assert!(t.running);
        assert_eq!(t.remaining, Some(90));
        let done =
            self_test_info(&json!({"ata_smart_data": {"self_test": {"status": {"value": 0}}}}));
        assert!(!done.running);
    }

    #[test]
    fn only_known_self_test_actions_are_accepted() {
        assert!(self_test_args("short").is_ok());
        assert!(self_test_args("-s off").is_err());
    }

    #[test]
    fn clean_drive_scores_100() {
        let h = score(&json!({"smart_status": {"passed": true}}));
        assert_eq!(h.percent, 100);
        assert!(h.reasons.is_empty());
    }

    #[test]
    fn bad_sectors_lower_the_score() {
        let h = score(&json!({"ata_smart_attributes": {"table": [
            {"id": 5, "raw": {"value": 10}},
            {"id": 197, "raw": {"value": 8}}
        ]}}));
        assert_eq!(h.percent, 76); // 100 - (5+5) - (10+4)
        assert_eq!(h.reasons.len(), 2);
    }

    #[test]
    fn failing_verdict_caps_the_score() {
        assert_eq!(
            score(&json!({"smart_status": {"passed": false}})).percent,
            10
        );
    }

    #[test]
    fn nvme_wear_and_written_bytes() {
        let s = parse_smart(&json!({
            "smart_status": {"passed": true},
            "nvme_smart_health_information_log": {"percentage_used": 7, "data_units_written": 2}
        }))
        .unwrap();
        assert_eq!(s.health.percent, 93);
        assert_eq!(s.bytes_written, Some(1_024_000));
    }

    #[test]
    fn missing_verdict_is_an_error_not_a_healthy_drive() {
        let j = json!({"smartctl": {"messages": [{"string": "Permission denied"}]}});
        assert_eq!(parse_smart(&j).err().as_deref(), Some("Permission denied"));
    }
}
