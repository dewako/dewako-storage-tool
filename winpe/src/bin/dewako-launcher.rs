//! The Dewako Storage Suite desktop of the recovery environment (WinPE).
//!
//! Part of the WinPE build (winpe/), separate from the desktop app. A plain Win32 window,
//! so it starts even where WebView2 does not. It opens the storage window
//! (DewakoRecovery.exe), the `dsb` console, a command prompt and the five hardware diagnostic tools,
//! shows the disks and the Windows installations it finds, and asks for a folder on a
//! real disk for logs and journals (WinPE's X: is a RAM disk). It never writes to a disk
//! by itself, except the log folder the user picks.
//!
//! Before a diagnostic tool starts, the launcher checks what that tool needs (.NET, WMI,
//! DirectShow, Windows Audio, WebView2). When something is missing it says
//! NOT SUPPORTED or DRIVER UNAVAILABLE and why, so a missing component is never mistaken
//! for broken hardware.
#![windows_subsystem = "windows"]

#[cfg(not(windows))]
fn main() {
    eprintln!("The Dewako launcher runs on Windows and in WinPE only.");
}

#[cfg(windows)]
fn main() {
    ui::run();
}

#[cfg(windows)]
mod ui {
    use app_lib::environment as env;
    use serde_json::{json, Value};
    use std::ffi::c_void;
    use std::os::windows::process::CommandExt;
    use std::path::{Path, PathBuf};
    use std::process::Command;
    use std::sync::Mutex;

    type Hwnd = isize;

    #[repr(C)]
    struct WndClassEx {
        size: u32,
        style: u32,
        proc_: unsafe extern "system" fn(Hwnd, u32, usize, isize) -> isize,
        cls_extra: i32,
        wnd_extra: i32,
        instance: isize,
        icon: isize,
        cursor: isize,
        background: isize,
        menu: *const u16,
        class_name: *const u16,
        icon_sm: isize,
    }
    #[repr(C)]
    struct Msg {
        hwnd: Hwnd,
        message: u32,
        wparam: usize,
        lparam: isize,
        time: u32,
        pt: [i32; 2],
        private: u32,
    }
    #[repr(C)]
    struct PowerStatus {
        ac_line: u8,
        battery_flag: u8,
        battery_percent: u8,
        saver: u8,
        life_time: u32,
        full_life_time: u32,
    }

    #[link(name = "user32")]
    unsafe extern "system" {
        fn RegisterClassExW(c: *const WndClassEx) -> u16;
        fn CreateWindowExW(ex: u32, class: *const u16, title: *const u16, style: u32, x: i32, y: i32, w: i32, h: i32, parent: Hwnd, menu: isize, inst: isize, param: *const c_void) -> Hwnd;
        fn DefWindowProcW(h: Hwnd, m: u32, w: usize, l: isize) -> isize;
        fn GetMessageW(m: *mut Msg, h: Hwnd, a: u32, b: u32) -> i32;
        fn TranslateMessage(m: *const Msg) -> i32;
        fn DispatchMessageW(m: *const Msg) -> isize;
        fn IsDialogMessageW(h: Hwnd, m: *const Msg) -> i32;
        fn PostQuitMessage(code: i32);
        fn MessageBoxW(h: Hwnd, text: *const u16, caption: *const u16, kind: u32) -> i32;
        fn SendMessageW(h: Hwnd, m: u32, w: usize, l: isize) -> isize;
        fn SetWindowTextW(h: Hwnd, t: *const u16) -> i32;
        fn ShowWindow(h: Hwnd, cmd: i32) -> i32;
        fn LoadCursorW(inst: isize, name: usize) -> isize;
        fn GetSysColorBrush(index: i32) -> isize;
        fn GetDlgItem(h: Hwnd, id: i32) -> Hwnd;
    }
    #[link(name = "gdi32")]
    unsafe extern "system" {
        fn CreateFontW(h: i32, w: i32, esc: i32, ori: i32, weight: i32, italic: u32, underline: u32, strike: u32, charset: u32, out: u32, clip: u32, quality: u32, pitch: u32, face: *const u16) -> isize;
    }
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn GetModuleHandleW(name: *const u16) -> isize;
        fn GetSystemPowerStatus(s: *mut PowerStatus) -> i32;
        fn GetLogicalDrives() -> u32;
        fn GetDriveTypeW(root: *const u16) -> u32;
        fn GetDiskFreeSpaceExW(root: *const u16, avail: *mut u64, total: *mut u64, free: *mut u64) -> i32;
        fn GetVolumeInformationW(root: *const u16, name: *mut u16, name_len: u32, serial: *mut u32, max: *mut u32, flags: *mut u32, fs: *mut u16, fs_len: u32) -> i32;
        fn LoadLibraryW(name: *const u16) -> isize;
        fn GetProcAddress(m: isize, name: *const u8) -> *const c_void;
    }

    fn w(s: &str) -> Vec<u16> {
        s.encode_utf16().chain(Some(0)).collect()
    }

    // Control ids.
    const ID_APP: i32 = 100;
    const ID_CONSOLE: i32 = 101;
    const ID_CMD: i32 = 102;
    const ID_DRIVER: i32 = 103;
    const ID_BITLOCKER: i32 = 104;
    const ID_REFRESH: i32 = 105;
    const ID_LOGVOL: i32 = 110;
    const ID_LOGUSE: i32 = 111;
    const ID_LOGTEXT: i32 = 112;
    const ID_TOOL: i32 = 120; // 120..125
    const ID_TOOLSTATE: i32 = 130; // 130..135
    const ID_INFO: i32 = 140;
    const ID_RESTART: i32 = 150;
    const ID_SHUTDOWN: i32 = 151;

    struct State {
        main: Hwnd,
        volumes: Vec<String>,
        tools: Vec<Tool>,
    }
    static STATE: Mutex<Option<State>> = Mutex::new(None);

    /// Where the launcher, the app, `dsb` and the tools are: the launcher's own folder
    /// (X:\DewakoSuite in the recovery image).
    fn home() -> PathBuf {
        std::env::current_exe().ok().and_then(|p| p.parent().map(Path::to_path_buf)).unwrap_or_else(|| PathBuf::from("."))
    }

    fn system_root() -> PathBuf {
        PathBuf::from(std::env::var("SystemRoot").unwrap_or_else(|_| r"X:\Windows".into()))
    }

    fn system_drive() -> String {
        std::env::var("SystemDrive").unwrap_or_else(|_| "X:".into()).to_uppercase()
    }

    // ============================================================ diagnostics checks

    #[derive(Clone)]
    struct Tool {
        name: &'static str,
        file: &'static str,
        /// "SUPPORTED", "NOT SUPPORTED", "DRIVER UNAVAILABLE" or "MISSING".
        verdict: &'static str,
        why: String,
    }

    struct Have {
        dotnet: bool,
        wmi: bool,
        directshow: bool,
        camera_driver: bool,
        audio: bool,
        webview2: Option<PathBuf>,
        /// What a WebView2 window needs besides the runtime: DXGI, Direct3D 11 and
        /// DirectComposition. Plain WinPE has none of them, and WebView2's browser process
        /// then exits at once without a window (seen on a WinPE 10.1.28000 VM).
        graphics: bool,
    }

    const WEBVIEW_IN_WINPE: &str = "WinPE does not include the Windows graphics components (DirectX, DirectComposition) that a WebView2 window needs, so it closes at once without a window.";

    fn have() -> Have {
        let s32 = system_root().join("System32");
        Have {
            dotnet: system_root().join(r"Microsoft.NET\Framework64\v4.0.30319\clr.dll").is_file() && s32.join("mscoree.dll").is_file(),
            wmi: s32.join(r"wbem\WMIsvc.dll").is_file() || s32.join(r"wbem\wmiprvse.exe").is_file(),
            directshow: s32.join("quartz.dll").is_file() && s32.join("devenum.dll").is_file(),
            camera_driver: s32.join(r"drivers\usbvideo.sys").is_file(),
            audio: s32.join("AudioSrv.dll").is_file() && s32.join("MMDevAPI.dll").is_file() && s32.join("AudioEng.dll").is_file(),
            webview2: webview2_folder(),
            graphics: ["dxgi.dll", "d3d11.dll", "dcomp.dll"].iter().all(|f| s32.join(f).is_file()),
        }
    }

    /// A WebView2 runtime the app and the Sound test can use: a fixed-version runtime in
    /// the image or on the media, or an installed one (not in WinPE).
    fn webview2_folder() -> Option<PathBuf> {
        let mut places = vec![home().join("WebView2")];
        if let Some(m) = media_root() {
            places.push(PathBuf::from(&m).join(r"DewakoSuite\WebView2"));
        }
        places.into_iter().find(|p| p.join("msedgewebview2.exe").is_file())
    }

    fn tools() -> Vec<Tool> {
        let h = have();
        let dir = home().join("Tools");
        let net = |extra: &[(bool, &str, &str, &'static str)]| -> (&'static str, String) {
            if !h.dotnet {
                return ("NOT SUPPORTED", "This tool is a .NET Framework 4 program and this image has no .NET Framework (WinPE-NetFx). Rebuild the media with diagnostics included.".into());
            }
            for (ok, what, why, verdict) in extra {
                if !ok {
                    return (verdict, format!("{what} is not available here: {why} This says nothing about the hardware itself."));
                }
            }
            ("SUPPORTED", String::new())
        };
        let mut out = Vec::new();
        let (v, why) = ("SUPPORTED", "Full-screen colour, grey and gradient patterns for checking the display by eye. It does not detect dead pixels automatically.".to_string());
        out.push(Tool { name: "Screen Test", file: "DewakoScreenTester.exe", verdict: v, why });
        let (v, why) = net(&[]);
        out.push(Tool { name: "Keyboard Test", file: "Dewako Keyboard Test1.exe", verdict: v, why });
        let (v, mut why) = net(&[(h.wmi, "WMI", "battery details come from WMI (WinPE-WMI).", "NOT SUPPORTED")]);
        if v == "SUPPORTED" {
            why = battery_note();
        }
        out.push(Tool { name: "Battery Test", file: "DewakoBatteryInfo-1.2.0.exe", verdict: v, why });
        let (v, why) = net(&[
            (h.wmi, "WMI", "the camera list comes from WMI (WinPE-WMI).", "NOT SUPPORTED"),
            (h.directshow, "The Windows camera stack (DirectShow)", "WinPE does not include Windows' camera and video components, so no camera can be opened here even if it works.", "NOT SUPPORTED"),
            (h.camera_driver, "The USB camera driver (usbvideo.sys)", "WinPE does not include it.", "DRIVER UNAVAILABLE"),
        ]);
        out.push(Tool { name: "Camera Test", file: "DewakoCameraTest.exe", verdict: v, why });
        let (v, why) = net(&[
            (h.webview2.is_some(), "The WebView2 runtime", "the Sound test shows its screen through WebView2, which is not in this image.", "NOT SUPPORTED"),
            (h.graphics, "A WebView2 window", WEBVIEW_IN_WINPE, "NOT SUPPORTED"),
            (h.audio, "Windows Audio", "WinPE has no Windows Audio service or audio drivers, so speakers and microphones cannot be opened here even if they work.", "DRIVER UNAVAILABLE"),
        ]);
        out.push(Tool { name: "Sound Test", file: "DewakoAudioTest.exe", verdict: v, why });
        for t in &mut out {
            if !dir.join(t.file).is_file() {
                t.verdict = "MISSING";
                t.why = format!("{} is not in {}. Rebuild the media with diagnostics included.", t.file, dir.display());
            }
        }
        out
    }

    /// One short line under a tool's verdict; the full reason is shown before it starts.
    fn hint(t: &Tool) -> String {
        match (t.name, t.verdict) {
            (_, "MISSING") => "Not on this media".into(),
            ("Screen Test", _) => "Colour and gradient patterns".into(),
            ("Battery Test", "SUPPORTED") => {
                let mut s = PowerStatus { ac_line: 0, battery_flag: 0, battery_percent: 0, saver: 0, life_time: 0, full_life_time: 0 };
                // SAFETY: a local struct of the documented layout.
                match (unsafe { GetSystemPowerStatus(&mut s) }, s.battery_flag) {
                    (0, _) | (_, 255) => "Battery state unknown".into(),
                    (_, 128) => "No battery reported".into(),
                    _ => format!("Battery {}%{}", s.battery_percent, if s.ac_line == 1 { ", on mains" } else { "" }),
                }
            }
            (_, "SUPPORTED") => String::new(),
            ("Camera Test", _) => "No camera stack in WinPE".into(),
            ("Sound Test", _) => "No audio stack in WinPE".into(),
            _ => "Click for the reason".into(),
        }
    }

    fn battery_note() -> String {
        let mut s = PowerStatus { ac_line: 0, battery_flag: 0, battery_percent: 0, saver: 0, life_time: 0, full_life_time: 0 };
        // SAFETY: a local struct of the documented layout.
        if unsafe { GetSystemPowerStatus(&mut s) } == 0 {
            return "The battery state could not be read.".into();
        }
        match s.battery_flag {
            128 => "No system battery is reported (a desktop, a virtual machine, or the battery driver is not loaded). This is not a battery fault.".into(),
            255 => "The battery state is unknown to Windows here; health details may be unavailable. This is not a battery fault.".into(),
            _ => format!("Battery reported: {}%{}.", s.battery_percent, if s.ac_line == 1 { ", on mains power" } else { "" }),
        }
    }

    // ============================================================ volumes and media

    struct Vol {
        root: String,
        label: String,
        fs: String,
        free: u64,
    }

    fn volumes() -> Vec<Vol> {
        // SAFETY: no arguments.
        let mask = unsafe { GetLogicalDrives() };
        let sys = system_drive();
        (2..26u32)
            .filter(|i| mask & (1 << i) != 0)
            .filter_map(|i| {
                let root = format!("{}:\\", (b'A' + i as u8) as char);
                if root.starts_with(&sys) {
                    return None;
                }
                let r = w(&root);
                // SAFETY: NUL-terminated root.
                let kind = unsafe { GetDriveTypeW(r.as_ptr()) };
                if kind != 2 && kind != 3 {
                    return None; // removable (2) or fixed (3) only
                }
                let (mut name, mut fs) = ([0u16; 64], [0u16; 32]);
                let (mut serial, mut max, mut flags) = (0u32, 0u32, 0u32);
                // SAFETY: buffers are passed with their lengths.
                let ok = unsafe { GetVolumeInformationW(r.as_ptr(), name.as_mut_ptr(), 64, &mut serial, &mut max, &mut flags, fs.as_mut_ptr(), 32) };
                if ok == 0 || flags & 0x0008_0000 != 0 {
                    return None; // unreadable, or FILE_READ_ONLY_VOLUME
                }
                let (mut avail, mut total, mut free) = (0u64, 0u64, 0u64);
                // SAFETY: out pointers to locals.
                unsafe { GetDiskFreeSpaceExW(r.as_ptr(), &mut avail, &mut total, &mut free) };
                let text = |b: &[u16]| String::from_utf16_lossy(&b[..b.iter().position(|&c| c == 0).unwrap_or(b.len())]);
                Some(Vol { root, label: text(&name), fs: text(&fs), free: avail })
            })
            .filter(|v| !env::is_recovery_media(&v.root))
            .collect()
    }

    /// The volume the recovery media was started from, found by its marker file.
    fn media_root() -> Option<String> {
        // SAFETY: no arguments.
        let mask = unsafe { GetLogicalDrives() };
        (2..26u32).filter(|i| mask & (1 << i) != 0).map(|i| format!("{}:\\", (b'A' + i as u8) as char)).find(|r| env::is_recovery_media(r))
    }

    /// Uses `root` for logs and journals from now on, for this launcher and every program
    /// it starts.
    fn use_log_folder(root: &str) -> Result<PathBuf, String> {
        let dir = PathBuf::from(root).join(env::RECOVERY_FOLDER);
        std::fs::create_dir_all(dir.join("logs")).map_err(|e| format!("{}: {e}", dir.display()))?;
        // A write test: a folder that cannot be written is no use for journals.
        let probe = dir.join("logs").join(".write-test");
        std::fs::write(&probe, b"ok").map_err(|e| format!("{} cannot be written: {e}", dir.display()))?;
        let _ = std::fs::remove_file(probe);
        // SAFETY: the launcher sets this before starting any program or thread that reads it.
        unsafe { std::env::set_var("DEWAKO_DATA_DIR", &dir) };
        env::log("session-start", json!({ "program": "launcher", "facts": env::session_facts(), "disks": disk_identities() }));
        Ok(dir)
    }

    /// A folder chosen in an earlier session on this computer.
    fn earlier_log_folder(vols: &[Vol]) -> Option<String> {
        vols.iter().find(|v| Path::new(&v.root).join(env::RECOVERY_FOLDER).join("logs").is_dir()).map(|v| v.root.clone())
    }

    fn disk_identities() -> Value {
        let o = app_lib::recovery_overview();
        Value::Array(
            o["disks"]
                .as_array()
                .into_iter()
                .flatten()
                .map(|d| json!({ "number": d["number"], "model": d["model"], "id": d["id"], "size": d["size"], "style": d["style"], "sector": d["sector"] }))
                .collect(),
        )
    }

    /// PCI class 01 is "mass storage controller" (SATA/AHCI, RAID, NVMe, SCSI, SAS), in the
    /// public PCI class code list; its compatible IDs read PCI\CC_01xx.
    fn is_storage_controller(compatible: &[String]) -> bool {
        compatible.iter().any(|id| id.to_ascii_uppercase().starts_with(r"PCI\CC_01"))
    }

    #[cfg(test)]
    mod tests {
        #[test]
        fn storage_controllers_are_found_by_their_pci_class() {
            let ids = |v: &[&str]| v.iter().map(|s| s.to_string()).collect::<Vec<_>>();
            assert!(super::is_storage_controller(&ids(&[r"PCI\VEN_8086&DEV_9A0B&CC_010400", r"PCI\CC_010400", r"PCI\CC_0104"])));
            assert!(super::is_storage_controller(&ids(&[r"pci\cc_010802"])));
            assert!(!super::is_storage_controller(&ids(&[r"PCI\CC_0200", r"PCI\CC_02"])));
            assert!(!super::is_storage_controller(&ids(&[r"USB\Class_08"])));
        }

        /// Lists this PC's storage controllers without a driver (read-only):
        /// `cargo test --bin dewako-launcher real_controllers -- --ignored --nocapture`.
        #[test]
        #[ignore]
        fn real_controllers() {
            let missing = super::controllers_without_driver();
            println!("without a driver: {missing:?}");
        }

        #[test]
        fn media_drivers_are_found_in_subfolders() {
            let root = std::env::temp_dir().join(format!("dewako-drivers-{}", std::process::id()));
            let deep = root.join(r"Drivers\IntelVMDd");
            std::fs::create_dir_all(&deep).unwrap();
            std::fs::write(deep.join("iaStorVD.inf"), b"").unwrap();
            std::fs::write(root.join(r"Drivers\README.txt"), b"").unwrap();
            std::fs::write(root.join(r"Drivers\raid.INF"), b"").unwrap();
            let found = super::media_infs(&root);
            let _ = std::fs::remove_dir_all(&root);
            assert_eq!(found.len(), 2, "{found:?}");
        }
    }

    // ============================================================ information text

    fn gb(b: u64) -> String {
        if b >= 1_000_000_000 { format!("{:.1} GB", b as f64 / 1e9) } else { format!("{} MB", b / 1_000_000) }
    }

    fn info_text() -> String {
        let mut t = String::new();
        let f = env::firmware();
        let facts = env::session_facts();
        t += &format!("{} {} - {}\r\n", env::PRODUCT, env::VERSION, env::edition());
        t += &format!("System: {}\r\n", env::os_build());
        t += &format!(
            "Firmware: {}   Secure Boot: {}   Memory: {} MB   Processors: {}\r\n\r\n",
            f["type"].as_str().unwrap_or("unknown"),
            match f["secure_boot"].as_bool() { Some(true) => "on", Some(false) => "off", None => "unknown" },
            facts["memory_mb"].as_u64().unwrap_or(0),
            facts["cpus"]
        );
        let o = app_lib::recovery_overview();
        t += "DISKS\r\n";
        for d in o["disks"].as_array().into_iter().flatten() {
            t += &format!(
                "  Disk {}: {}  {}  {}  {}-byte sectors{}{}\r\n",
                d["number"],
                d["model"].as_str().unwrap_or("?"),
                gb(d["size"].as_u64().unwrap_or(0)),
                env::style_text(d["style"].as_str().unwrap_or(""), d["id"].as_str().unwrap_or(""), d["partitions"].as_array().map_or(0, |p| p.len())),
                d["sector"],
                if d["system"] == true { "  [recovery media: protected]" } else { "" },
                if d["readonly"] == true { "  [read-only]" } else { "" }
            );
            for p in d["partitions"].as_array().into_iter().flatten() {
                let letter = p["letter"].as_str().filter(|l| !l.is_empty()).map(|l| format!("{l}: ")).unwrap_or_default();
                t += &format!(
                    "      {} {}{} {} {}\r\n",
                    p["number"],
                    letter,
                    p["type"].as_str().unwrap_or(""),
                    p["fs"].as_str().unwrap_or(""),
                    gb(p["size"].as_u64().unwrap_or(0))
                );
            }
        }
        let missing = controllers_without_driver();
        if !missing.is_empty() {
            t += "\r\nSTORAGE CONTROLLERS WITHOUT A DRIVER (their disks are not listed above)\r\n";
            for m in &missing {
                t += &format!("  {m}\r\n");
            }
            t += "  Load its driver (.inf) with Load storage driver, or put the driver in the media's Drivers folder: it loads at start.\r\n";
        }
        let loaded = AUTOLOADED.lock().map(|l| l.clone()).unwrap_or_default();
        if !loaded.is_empty() {
            t += "\r\nDRIVERS LOADED FROM THE MEDIA AT START\r\n";
            for (inf, ok) in &loaded {
                t += &format!("  {}  {inf}\r\n", if *ok { "loaded" } else { "FAILED" });
            }
        }
        let win = &o["windows"];
        t += "\r\nWINDOWS INSTALLATIONS (offline)\r\n";
        let inst = win["installations"].as_array().cloned().unwrap_or_default();
        if inst.is_empty() {
            t += "  None found on the mounted volumes. A BitLocker-encrypted Windows volume must be unlocked first (Unlock BitLocker).\r\n";
        }
        for i in inst {
            t += &format!(
                "  {}  kernel: {}  EFI boot files: {}  BIOS boot files: {}  recovery image: {}\r\n",
                i["root"].as_str().unwrap_or(""),
                yes(&i["has_kernel"]),
                yes(&i["efi_boot_files"]),
                yes(&i["bios_boot_files"]),
                yes(&i["recovery_image"])
            );
        }
        t += "\r\nEFI SYSTEM PARTITIONS\r\n";
        let esps = win["efi_system_partitions"].as_array().cloned().unwrap_or_default();
        if esps.is_empty() {
            t += "  None mounted (BIOS/MBR systems have none; WinPE may leave an ESP without a drive letter).\r\n";
        }
        for e in esps {
            t += &format!(
                "  Disk {} partition {}  Windows Boot Manager: {}  BCD store: {}  fallback loader: {}\r\n",
                e["disk"],
                e["partition"],
                yes(&e["windows_boot_manager"]),
                yes(&e["bcd_store"]),
                yes(&e["fallback_loader"])
            );
        }
        t += "\r\nBoot repair is not part of this version: this list is for diagnosis only.\r\n";
        t
    }

    fn yes(v: &Value) -> &'static str {
        if v == &Value::Bool(true) { "yes" } else { "no" }
    }

    // ============================================================ actions

    fn message(owner: Hwnd, text: &str, kind: u32) -> i32 {
        let (t, c) = (w(text), w(env::PRODUCT));
        // SAFETY: NUL-terminated strings.
        unsafe { MessageBoxW(owner, t.as_ptr(), c.as_ptr(), kind) }
    }

    const NEW_CONSOLE: u32 = 0x10;

    fn console(title: &str, command: &str) -> std::io::Result<()> {
        Command::new("cmd.exe").raw_arg(format!("/k \"title {title} & {command}\"")).current_dir(home()).creation_flags(NEW_CONSOLE).spawn().map(|_| ())
    }

    fn start_app(owner: Hwnd) {
        // The recovery environment's own storage window (a separate build from the desktop
        // app, whose WebView2 window cannot run in WinPE).
        let exe = home().join("DewakoRecovery.exe");
        if !exe.is_file() {
            message(owner, &format!("{} is missing from this image.", exe.display()), 0x10);
            return;
        }
        if env::data_dir().is_err() {
            if message(owner, "No log folder is chosen yet. Journals of clones, partition changes, backups and restores must be kept on a real disk, so those operations will refuse to start until you choose one (Log folder, top right).\n\nOpen the storage window anyway, for looking only?", 0x34) != 6 {
                return;
            }
        }
        env::log("launch", json!({ "program": "recovery-gui" }));
        if let Err(e) = Command::new(&exe).current_dir(home()).spawn() {
            message(owner, &format!("The storage window did not start: {e}"), 0x10);
        }
    }

    fn start_tool(owner: Hwnd, i: usize) {
        let Some(t) = STATE.lock().ok().and_then(|s| s.as_ref().map(|s| s.tools[i].clone())) else { return };
        let path = home().join("Tools").join(t.file);
        if t.verdict == "MISSING" {
            message(owner, &t.why, 0x10);
            return;
        }
        if t.verdict != "SUPPORTED" {
            let text = format!("{}: {}\n\n{}\n\nWhatever it shows here is not a hardware result. Start it anyway?", t.name, t.verdict, t.why);
            if message(owner, &text, 0x34) != 6 {
                return;
            }
        }
        let mut c = Command::new(&path);
        c.current_dir(home().join("Tools"));
        if let Some(f) = webview2_folder() {
            c.env("WEBVIEW2_BROWSER_EXECUTABLE_FOLDER", f);
        }
        env::log("diagnostic", json!({ "tool": t.name, "file": t.file, "verdict": t.verdict }));
        if let Err(e) = c.spawn() {
            message(owner, &format!("{} did not start: {e}", t.name), 0x10);
        }
    }

    /// Loads one storage driver (.inf) now, with WinPE's drvload. Nothing is installed
    /// on any disk.
    fn load_driver(owner: Hwnd) {
        let Some(inf) = open_inf(owner) else { return };
        let (_, text) = drvload(Path::new(&inf));
        message(owner, &format!("{inf}\n\n{text}\n\nPress Refresh to see newly found disks."), 0x40);
    }

    /// Runs drvload on one .inf: whether it loaded, and what drvload said.
    fn drvload(inf: &Path) -> (bool, String) {
        let out = Command::new(system_root().join(r"System32\drvload.exe")).arg(inf).creation_flags(0x0800_0000).output();
        let (ok, text) = match out {
            Ok(o) => (o.status.success(), format!("{}{}", String::from_utf8_lossy(&o.stdout), String::from_utf8_lossy(&o.stderr)).trim().to_string()),
            Err(e) => (false, format!("drvload could not run: {e}")),
        };
        env::log("driver-load", json!({ "inf": inf, "ok": ok, "output": text }));
        (ok, text)
    }

    /// What the start-up driver load did, for the information panel.
    static AUTOLOADED: Mutex<Vec<(String, bool)>> = Mutex::new(Vec::new());

    /// The .inf files in the media's Drivers folder and its subfolders (four levels).
    fn media_infs(root: &Path) -> Vec<PathBuf> {
        fn walk(dir: &Path, depth: u32, out: &mut Vec<PathBuf>) {
            let Ok(entries) = std::fs::read_dir(dir) else { return };
            let mut entries: Vec<PathBuf> = entries.flatten().map(|e| e.path()).collect();
            entries.sort();
            for p in entries {
                if p.is_dir() && depth < 4 {
                    walk(&p, depth + 1, out);
                } else if p.extension().is_some_and(|e| e.eq_ignore_ascii_case("inf")) {
                    out.push(p);
                }
            }
        }
        let mut out = Vec::new();
        walk(&root.join("Drivers"), 0, &mut out);
        out
    }

    /// In WinPE, loads every driver in the media's Drivers folder into memory, so disks
    /// behind Intel RST/VMD or a RAID controller show up without a click. Loading a
    /// driver changes nothing on any disk.
    fn autoload_drivers() {
        if !env::is_winpe() {
            return;
        }
        let Some(root) = media_root() else { return };
        let done: Vec<(String, bool)> = media_infs(Path::new(&root))
            .into_iter()
            .map(|inf| {
                let (ok, _) = drvload(&inf);
                (inf.display().to_string(), ok)
            })
            .collect();
        *AUTOLOADED.lock().unwrap_or_else(|p| p.into_inner()) = done;
    }

    /// Storage controllers Windows found but has no working driver for: their name and
    /// hardware ID, to look the driver up with. Read through SetupAPI and the
    /// configuration manager, which WinPE has.
    fn controllers_without_driver() -> Vec<String> {
        #[repr(C)]
        struct DevInfoData {
            size: u32,
            class: [u8; 16],
            devinst: u32,
            reserved: usize,
        }
        #[link(name = "setupapi")]
        unsafe extern "system" {
            fn SetupDiGetClassDevsW(class: *const c_void, enumerator: *const u16, parent: Hwnd, flags: u32) -> isize;
            fn SetupDiEnumDeviceInfo(set: isize, index: u32, data: *mut DevInfoData) -> i32;
            fn SetupDiGetDeviceRegistryPropertyW(set: isize, data: *mut DevInfoData, property: u32, kind: *mut u32, buffer: *mut u8, size: u32, needed: *mut u32) -> i32;
            fn SetupDiDestroyDeviceInfoList(set: isize) -> i32;
        }
        #[link(name = "cfgmgr32")]
        unsafe extern "system" {
            fn CM_Get_DevNode_Status(status: *mut u32, problem: *mut u32, devinst: u32, flags: u32) -> u32;
        }
        // SAFETY: SetupAPI calls with buffers passed with their sizes; the list is destroyed.
        unsafe {
            let set = SetupDiGetClassDevsW(std::ptr::null(), std::ptr::null(), 0, 0x2 | 0x4); // PRESENT | ALLCLASSES
            if set == -1 {
                return Vec::new();
            }
            let property = |data: &mut DevInfoData, which: u32| -> Vec<String> {
                let mut buffer = vec![0u8; 4096];
                if SetupDiGetDeviceRegistryPropertyW(set, data, which, std::ptr::null_mut(), buffer.as_mut_ptr(), buffer.len() as u32, std::ptr::null_mut()) == 0 {
                    return Vec::new();
                }
                let wide: Vec<u16> = buffer.chunks_exact(2).map(|c| u16::from_le_bytes([c[0], c[1]])).collect();
                wide.split(|&c| c == 0).filter(|s| !s.is_empty()).map(String::from_utf16_lossy).collect()
            };
            let mut out = Vec::new();
            for index in 0.. {
                let mut data = DevInfoData { size: std::mem::size_of::<DevInfoData>() as u32, class: [0; 16], devinst: 0, reserved: 0 };
                if SetupDiEnumDeviceInfo(set, index, &mut data) == 0 {
                    break;
                }
                let (mut status, mut problem) = (0u32, 0u32);
                if CM_Get_DevNode_Status(&mut status, &mut problem, data.devinst, 0) != 0 || problem == 0 {
                    continue;
                }
                let ids = property(&mut data, 1); // SPDRP_HARDWAREID
                let compatible = property(&mut data, 2); // SPDRP_COMPATIBLEIDS
                if !is_storage_controller(&compatible) {
                    continue;
                }
                let name = property(&mut data, 0).into_iter().next().unwrap_or_else(|| "Unknown storage controller".into());
                out.push(format!("{name}  ({})  problem code {problem}", ids.first().map(String::as_str).unwrap_or("no hardware ID")));
            }
            SetupDiDestroyDeviceInfoList(set);
            out
        }
    }

    /// The common file dialog, loaded at run time so the launcher still starts without it.
    fn open_inf(owner: Hwnd) -> Option<String> {
        #[repr(C)]
        struct OpenFileName {
            size: u32,
            owner: Hwnd,
            instance: isize,
            filter: *const u16,
            custom: *mut u16,
            max_custom: u32,
            filter_index: u32,
            file: *mut u16,
            max_file: u32,
            file_title: *mut u16,
            max_title: u32,
            initial_dir: *const u16,
            title: *const u16,
            flags: u32,
            file_offset: u16,
            ext_offset: u16,
            def_ext: *const u16,
            cust_data: isize,
            hook: isize,
            template: *const u16,
            reserved: *mut c_void,
            reserved2: u32,
            flags_ex: u32,
        }
        let lib = w("comdlg32.dll");
        // SAFETY: NUL-terminated names; the function pointer has the documented signature.
        let f = unsafe {
            let m = LoadLibraryW(lib.as_ptr());
            if m == 0 {
                None
            } else {
                let p = GetProcAddress(m, c"GetOpenFileNameW".as_ptr().cast());
                (!p.is_null()).then(|| std::mem::transmute::<*const c_void, unsafe extern "system" fn(*mut OpenFileName) -> i32>(p))
            }
        };
        let Some(f) = f else {
            message(owner, "The file dialog is not available here. Open a command prompt and run: drvload <path to the .inf>", 0x30);
            return None;
        };
        let filter: Vec<u16> = "Driver information (*.inf)\0*.inf\0\0".encode_utf16().collect();
        let title = w("Load a storage driver (.inf)");
        let mut buf = vec![0u16; 1024];
        let mut o = OpenFileName {
            size: std::mem::size_of::<OpenFileName>() as u32,
            owner,
            instance: 0,
            filter: filter.as_ptr(),
            custom: std::ptr::null_mut(),
            max_custom: 0,
            filter_index: 1,
            file: buf.as_mut_ptr(),
            max_file: buf.len() as u32,
            file_title: std::ptr::null_mut(),
            max_title: 0,
            initial_dir: std::ptr::null(),
            title: title.as_ptr(),
            flags: 0x1000 | 0x800 | 0x8, // FILEMUSTEXIST | PATHMUSTEXIST | NOCHANGEDIR
            file_offset: 0,
            ext_offset: 0,
            def_ext: std::ptr::null(),
            cust_data: 0,
            hook: 0,
            template: std::ptr::null(),
            reserved: std::ptr::null_mut(),
            reserved2: 0,
            flags_ex: 0,
        };
        // SAFETY: the struct is fully initialised and its buffers outlive the call.
        (unsafe { f(&mut o) } != 0).then(|| String::from_utf16_lossy(&buf[..buf.iter().position(|&c| c == 0).unwrap_or(0)]))
    }

    fn bitlocker(owner: Hwnd) {
        let tool = system_root().join(r"System32\manage-bde.exe");
        if !tool.is_file() {
            message(owner, "BitLocker tools (WinPE-SecureStartup) are not in this image.", 0x30);
            return;
        }
        // The key is typed by the user into manage-bde itself; the launcher never sees it.
        let help = "echo Volumes and their BitLocker state: & manage-bde -status & echo. & echo To unlock with a recovery password:  manage-bde -unlock D: -RecoveryPassword <48 digits> & echo To unlock with a password:           manage-bde -unlock D: -Password & echo Then press Refresh in the Dewako launcher.";
        if let Err(e) = console("Unlock BitLocker", help) {
            message(owner, &format!("{e}"), 0x10);
        }
    }

    fn power(owner: Hwnd, restart: bool) {
        let what = if restart { "restart" } else { "shut down" };
        if !env::is_winpe() {
            message(owner, &format!("Not in the recovery environment: {what} this computer from Windows instead."), 0x40);
            return;
        }
        let text = format!("Make sure no clone, backup, restore or partition change is still running.\n\n{} now?", if restart { "Restart" } else { "Shut down" });
        if message(owner, &text, 0x34) != 6 {
            return;
        }
        env::log("power", json!({ "action": what }));
        let _ = Command::new(system_root().join(r"System32\wpeutil.exe")).arg(if restart { "Reboot" } else { "Shutdown" }).spawn();
    }

    // ============================================================ window

    unsafe fn child(parent: Hwnd, class: &str, text: &str, style: u32, x: i32, y: i32, wd: i32, ht: i32, id: i32, font: isize) -> Hwnd {
        let (c, t) = (w(class), w(text));
        // SAFETY: valid class and text; the parent exists.
        let h = unsafe { CreateWindowExW(0, c.as_ptr(), t.as_ptr(), 0x5000_0000 | style, x, y, wd, ht, parent, id as isize, GetModuleHandleW(std::ptr::null()), std::ptr::null()) };
        // SAFETY: WM_SETFONT on a window just made.
        unsafe { SendMessageW(h, 0x30, font as usize, 1) };
        h
    }

    fn set_text(owner: Hwnd, id: i32, text: &str) {
        let t = w(text);
        // SAFETY: the control belongs to this window; the text is NUL-terminated.
        unsafe { SetWindowTextW(GetDlgItem(owner, id), t.as_ptr()) };
    }

    fn refresh(owner: Hwnd) {
        set_text(owner, ID_INFO, "Reading the disks...");
        set_text(owner, ID_INFO, &info_text());
        let vols = volumes();
        // SAFETY: combo box messages to our own control.
        unsafe {
            let combo = GetDlgItem(owner, ID_LOGVOL);
            SendMessageW(combo, 0x14B, 0, 0); // CB_RESETCONTENT
            for v in &vols {
                let t = w(&format!("{}  {}  {}  {} free", v.root, if v.label.is_empty() { "(no label)" } else { &v.label }, v.fs, gb(v.free)));
                SendMessageW(combo, 0x143, 0, t.as_ptr() as isize); // CB_ADDSTRING
            }
            if !vols.is_empty() {
                SendMessageW(combo, 0x14E, 0, 0); // CB_SETCURSEL
            }
        }
        log_status(owner);
        if let Ok(mut s) = STATE.lock()
            && let Some(s) = s.as_mut()
        {
            s.volumes = vols.into_iter().map(|v| v.root).collect();
        }
    }

    fn log_status(owner: Hwnd) {
        let text = match env::data_dir() {
            Ok(d) => format!("Logs and journals: {}", d.display()),
            Err(_) => "No log folder yet: logs and journals would be lost at restart. Pick a disk and press Use.".into(),
        };
        set_text(owner, ID_LOGTEXT, &text);
    }

    unsafe extern "system" fn proc_(h: Hwnd, msg: u32, wp: usize, lp: isize) -> isize {
        match msg {
            0x111 => {
                let id = (wp & 0xFFFF) as i32;
                match id {
                    ID_APP => start_app(h),
                    ID_CONSOLE => {
                        if let Err(e) = console("Dewako storage console (dsb)", "dsb.exe & echo. & echo Type dsb disks to list the disks.") {
                            message(h, &format!("{e}"), 0x10);
                        }
                    }
                    ID_CMD => {
                        let _ = console("Command prompt", "ver");
                    }
                    ID_DRIVER => load_driver(h),
                    ID_BITLOCKER => bitlocker(h),
                    ID_REFRESH => refresh(h),
                    ID_LOGUSE => {
                        // SAFETY: our own combo box.
                        let sel = unsafe { SendMessageW(GetDlgItem(h, ID_LOGVOL), 0x147, 0, 0) }; // CB_GETCURSEL
                        let root = STATE.lock().ok().and_then(|s| s.as_ref().and_then(|s| s.volumes.get(sel.max(0) as usize).cloned()));
                        match root {
                            Some(r) => match use_log_folder(&r) {
                                Ok(d) => {
                                    log_status(h);
                                    message(h, &format!("Logs and journals now go to {}.", d.display()), 0x40);
                                }
                                Err(e) => {
                                    message(h, &e, 0x10);
                                }
                            },
                            None => {
                                message(h, "No writable disk volume was found. Load a storage driver, or connect a USB drive and press Refresh.", 0x30);
                            }
                        }
                    }
                    ID_RESTART => power(h, true),
                    ID_SHUTDOWN => power(h, false),
                    i if (ID_TOOL..ID_TOOL + 5).contains(&i) => start_tool(h, (i - ID_TOOL) as usize),
                    _ => {}
                }
                0
            }
            // Closing the desktop in WinPE would leave only a console: ask first.
            0x10 if env::is_winpe() => {
                if message(h, "Close the Dewako desktop? The command prompt stays open; type DewakoLauncher to bring it back.", 0x34) == 6 {
                    // SAFETY: default handling destroys the window.
                    unsafe { DefWindowProcW(h, msg, wp, lp) }
                } else {
                    0
                }
            }
            0x02 => {
                // SAFETY: ends this thread's message loop.
                unsafe { PostQuitMessage(0) };
                0
            }
            // SAFETY: default handling for everything else.
            _ => unsafe { DefWindowProcW(h, msg, wp, lp) },
        }
    }

    pub fn run() {
        let class = w("DewakoLauncher");
        // SAFETY: Win32 window creation with valid, NUL-terminated strings; every handle
        // used belongs to this thread.
        unsafe {
            let inst = GetModuleHandleW(std::ptr::null());
            let wc = WndClassEx {
                size: std::mem::size_of::<WndClassEx>() as u32,
                style: 3,
                proc_,
                cls_extra: 0,
                wnd_extra: 0,
                instance: inst,
                icon: 0,
                cursor: LoadCursorW(0, 32512),
                background: GetSysColorBrush(15),
                menu: std::ptr::null(),
                class_name: class.as_ptr(),
                icon_sm: 0,
            };
            RegisterClassExW(&wc);
            let title = w(&format!("{} {} - Recovery Environment", env::PRODUCT, env::VERSION));
            let main = CreateWindowExW(0x0001_0000, class.as_ptr(), title.as_ptr(), 0x00CF_0000, 0x8000_0000u32 as i32, 0x8000_0000u32 as i32, 1024, 780, 0, 0, inst, std::ptr::null());
            let face = w("Segoe UI");
            let font = CreateFontW(-15, 0, 0, 0, 400, 0, 0, 0, 1, 0, 0, 5, 0, face.as_ptr());
            let big = CreateFontW(-28, 0, 0, 0, 700, 0, 0, 0, 1, 0, 0, 5, 0, face.as_ptr());
            let bold = CreateFontW(-16, 0, 0, 0, 700, 0, 0, 0, 1, 0, 0, 5, 0, face.as_ptr());

            child(main, "STATIC", env::PRODUCT, 0, 20, 12, 600, 36, 1, big);
            child(main, "STATIC", &format!("Version {}  -  {}  -  nothing changes on any disk until you choose an operation and confirm its target", env::VERSION, env::edition()), 0, 22, 50, 970, 22, 2, font);

            // Storage
            child(main, "BUTTON", "Storage", 7, 20, 82, 360, 300, 3, bold);
            child(main, "BUTTON", "Open Dewako Storage Suite", 0x0001_0000, 36, 110, 328, 44, ID_APP, bold);
            child(main, "BUTTON", "Storage console (dsb)", 0x0001_0000, 36, 162, 328, 34, ID_CONSOLE, font);
            child(main, "BUTTON", "Load storage driver (.inf)...", 0x0001_0000, 36, 202, 328, 34, ID_DRIVER, font);
            child(main, "BUTTON", "Unlock BitLocker volume...", 0x0001_0000, 36, 242, 328, 34, ID_BITLOCKER, font);
            child(main, "BUTTON", "Command prompt", 0x0001_0000, 36, 282, 328, 34, ID_CMD, font);
            child(main, "BUTTON", "Refresh disks", 0x0001_0000, 36, 322, 328, 34, ID_REFRESH, font);

            // Hardware diagnostics
            child(main, "BUTTON", "Hardware Diagnostics", 7, 20, 392, 360, 300, 4, bold);
            let list = tools();
            for (i, t) in list.iter().enumerate() {
                let y = 420 + i as i32 * 52;
                child(main, "BUTTON", t.name, 0x0001_0000, 36, y, 150, 34, ID_TOOL + i as i32, font);
                let state = child(main, "STATIC", t.verdict, 0, 196, y + 2, 176, 20, ID_TOOLSTATE + i as i32, bold);
                let _ = state;
                child(main, "STATIC", &hint(t), 0, 196, y + 22, 176, 18, 0, font);
            }

            // Log folder
            child(main, "BUTTON", "Log folder (logs and operation journals)", 7, 400, 82, 600, 96, 5, bold);
            child(main, "COMBOBOX", "", 0x0001_0000 | 3 | 0x0020_0000, 416, 108, 420, 300, ID_LOGVOL, font);
            child(main, "BUTTON", "Use", 0x0001_0000, 846, 106, 140, 30, ID_LOGUSE, font);
            child(main, "STATIC", "", 0, 416, 144, 570, 22, ID_LOGTEXT, font);

            // Information
            child(main, "BUTTON", "This computer", 7, 400, 186, 600, 506, 6, bold);
            child(main, "EDIT", "", 0x0080_0000 | 0x4 | 0x800 | 0x0020_0000 | 0x0010_0000 | 0x40, 416, 212, 570, 466, ID_INFO, font);

            // Power
            child(main, "BUTTON", "Restart", 0x0001_0000, 706, 702, 140, 32, ID_RESTART, font);
            child(main, "BUTTON", "Shut down", 0x0001_0000, 856, 702, 140, 32, ID_SHUTDOWN, font);

            *STATE.lock().unwrap_or_else(|p| p.into_inner()) = Some(State { main, volumes: vec![], tools: list });
            // A folder chosen in an earlier session on this computer is used again.
            if env::data_dir().is_err()
                && let Some(r) = earlier_log_folder(&volumes())
            {
                let _ = use_log_folder(&r);
            }
            autoload_drivers();
            refresh(main);
            ShowWindow(main, if env::is_winpe() { 3 } else { 1 });
            let mut m = Msg { hwnd: 0, message: 0, wparam: 0, lparam: 0, time: 0, pt: [0, 0], private: 0 };
            while GetMessageW(&mut m, 0, 0, 0) > 0 {
                if IsDialogMessageW(main, &m) == 0 {
                    TranslateMessage(&m);
                    DispatchMessageW(&m);
                }
            }
        }
        let _ = STATE.lock().map(|s| s.as_ref().map(|s| s.main));
    }
}
