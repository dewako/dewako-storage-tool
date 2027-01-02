//! Dewako Storage Suite – the native storage window of the recovery environment.
//!
//! WinPE cannot run the WebView2 storage app (see docs/WINPE.md), so this is a plain
//! Win32 window over the same engine: disks, backup, restore, archive verification,
//! whole-disk clone, partition changes, file system checks, deleted files and interrupted
//! jobs, and an About window. Every request goes through
//! the engine's own checks, exactly as in the app and in `dsb`, after a warning that
//! names the disk and what is lost, with No as its default answer. Nothing starts by itself, and no
//! disk is written because it was connected.
//!
//! Passwords are read from the edit control into zeroized memory, passed to the engine
//! and cleared from the window; they are never stored or logged.
#![windows_subsystem = "windows"]

#[cfg(not(windows))]
fn main() {
    eprintln!("The Dewako recovery window runs on Windows and in WinPE only.");
}

#[cfg(windows)]
fn main() {
    ui::run();
}

#[cfg(windows)]
mod ui {
    use app_lib::backup::codec::{Algorithm, Compression};
    use app_lib::backup::engine::{self, BackupRequest, RestoreRequest, SourceRequest};
    use app_lib::backup::restore::Scope;
    use app_lib::environment as env;
    use app_lib::ops;
    use serde_json::{json, Value};
    use std::ffi::c_void;
    use std::sync::atomic::{AtomicIsize, Ordering::Relaxed};
    use std::sync::Mutex;
    use zeroize::{Zeroize, Zeroizing};

    #[path = "../../recovery_plan.rs"]
    mod plan;
    #[path = "../../recovery_files.rs"]
    mod files;
    #[path = "../../recovery_look.rs"]
    mod look;
    #[path = "../../about.rs"]
    mod about;
    #[path = "../../style.rs"]
    #[allow(dead_code)] // shared with the launcher
    mod style;
    use style::{place, px, DrawItem, Rect};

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
        fn SendMessageW(h: Hwnd, m: u32, w: usize, l: isize) -> isize;
        fn SetWindowTextW(h: Hwnd, t: *const u16) -> i32;
        fn GetWindowTextW(h: Hwnd, t: *mut u16, n: i32) -> i32;
        fn GetWindowTextLengthW(h: Hwnd) -> i32;
        fn ShowWindow(h: Hwnd, cmd: i32) -> i32;
        fn EnableWindow(h: Hwnd, on: i32) -> i32;
        fn LoadCursorW(inst: isize, name: usize) -> isize;
        fn GetDlgItem(h: Hwnd, id: i32) -> Hwnd;
        fn GetDlgCtrlID(h: Hwnd) -> i32;
        fn SetTimer(h: Hwnd, id: usize, ms: u32, f: *const c_void) -> usize;
        fn InvalidateRect(h: Hwnd, r: *const Rect, erase: i32) -> i32;
        fn GetClientRect(h: Hwnd, r: *mut Rect) -> i32;
        fn GetCursorPos(p: *mut [i32; 2]) -> i32;
        fn ScreenToClient(h: Hwnd, p: *mut [i32; 2]) -> i32;
    }
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn GetModuleHandleW(name: *const u16) -> isize;
        fn LoadLibraryW(name: *const u16) -> isize;
        fn GetProcAddress(m: isize, name: *const u8) -> *const c_void;
    }

    fn w(s: &str) -> Vec<u16> {
        s.encode_utf16().chain(Some(0)).collect()
    }

    static MAIN: AtomicIsize = AtomicIsize::new(0);

    // ------------------------------------------------------------ control ids
    const NAV: i32 = 10; // 10..18
    /// The tabs. The last, About, opens the About window instead of a page.
    const PAGES: [&str; 8] = ["Disks", "Back up", "Restore", "Clone", "Partitions", "Recover files", "Interrupted jobs", "About"];
    const PAGE_FILES: usize = 5;
    const PAGE_JOBS: usize = 6;
    const TAB_ABOUT: usize = 7;

    const ID_DATA: i32 = 20;
    const ID_STATUS: i32 = 30;
    const ID_BAR: i32 = 31;
    const ID_CANCEL: i32 = 32;
    const ID_LOG: i32 = 33;

    const ID_D_REFRESH: i32 = 100;
    const ID_D_CARDS: i32 = 101;
    const ID_D_WRITE: i32 = 102;
    const ID_D_ALLOW: i32 = 103;

    const ID_SIDE: i32 = 900; // 900..906
    const ID_THEME: i32 = 910;

    const ID_B_DISK: i32 = 200;
    const ID_B_PATH: i32 = 201;
    const ID_B_BROWSE: i32 = 202;
    const ID_B_EVERY: i32 = 203;
    const ID_B_COMP: i32 = 204;
    const ID_B_ENC: i32 = 205;
    const ID_B_PW: i32 = 206;
    const ID_B_PW2: i32 = 207;
    const ID_B_START: i32 = 208;

    const ID_R_PATH: i32 = 300;
    const ID_R_BROWSE: i32 = 301;
    const ID_R_OPEN: i32 = 302;
    const ID_R_INFO: i32 = 303;
    const ID_R_PW: i32 = 304;
    const ID_R_ISKEY: i32 = 305;
    const ID_R_UNLOCK: i32 = 306;
    const ID_R_DISK: i32 = 307;
    const ID_R_VERIFY: i32 = 308;
    const ID_R_NEWID: i32 = 309;
    const ID_R_LETTERS: i32 = 310;
    const ID_R_PLAN: i32 = 311;
    const ID_R_CHECK: i32 = 312;
    const ID_R_SALVAGE: i32 = 314;
    const ID_R_PLANTEXT: i32 = 313;
    const ID_R_START: i32 = 316;

    const ID_C_SRC: i32 = 400;
    const ID_C_DST: i32 = 401;
    const ID_C_MODE: i32 = 402;
    const ID_C_VERIFY: i32 = 403;
    const ID_C_NEWID: i32 = 404;
    const ID_C_START: i32 = 406;

    const ID_P_DISK: i32 = 500;
    const ID_P_LIST: i32 = 501;
    const ID_P_FREE: i32 = 502;
    const ID_P_ACT: i32 = 503;
    const ID_P_SIZE: i32 = 504;
    const ID_P_FS: i32 = 505;
    const ID_P_LABEL: i32 = 506;
    const ID_P_LETTER: i32 = 507;
    const ID_P_STYLE: i32 = 508;
    const ID_P_APPLY: i32 = 510;
    const ID_P_HELP: i32 = 511;
    const ID_P_MAP: i32 = 512;

    const ID_F_FROM: i32 = 800;
    const ID_F_FIND: i32 = 801;
    const ID_F_FILTER: i32 = 802;
    const ID_F_COUNT: i32 = 803;
    const ID_F_LIST: i32 = 804;
    const ID_F_TO: i32 = 805;
    const ID_F_SOME: i32 = 806;
    const ID_F_ALL: i32 = 807;


    const ID_J_REFRESH: i32 = 600;
    const ID_J_LIST: i32 = 601;
    const ID_J_PW: i32 = 602;
    const ID_J_CONTINUE: i32 = 603;
    const ID_J_TEXT: i32 = 604;
    const ID_J_CLOSE: i32 = 605;

    const ACTIONS: [(&str, &str); 11] = [
        ("initialize", "Initialize a blank disk (GPT or MBR)"),
        ("create", "Create a partition in the selected unallocated space"),
        ("format", "Format the selected partition"),
        ("delete", "Delete the selected partition"),
        ("letter", "Assign a drive letter"),
        ("unletter", "Remove the drive letter"),
        ("label", "Change the volume label"),
        ("resize", "Resize the selected partition (NTFS, exFAT)"),
        ("split", "Split a new partition off the selected one (NTFS, exFAT)"),
        ("online", "Bring the disk online (an offline copy gets a disk ID of its own)"),
        // No repair: chkdsk writes by drive letter, which cannot be tied to the allowed disk.
        ("check", "Check the file system (read-only)"),
    ];

    #[derive(Clone, Copy, PartialEq)]
    enum Active {
        None,
        /// The backup engine's job: backup, restore, verification, resume.
        Job,
        Clone,
        Partition,
        /// A queue of partition changes, or an interrupted one being continued.
        Plan,
        /// Listing or recovering deleted files.
        Files,
    }

    struct State {
        pages: Vec<Vec<Hwnd>>,
        disks: Vec<Value>,
        /// The partitions listed on the Partitions page, in list order.
        parts: Vec<Value>,
        jobs: Vec<Value>,
        found: files::Found,
        /// The archive opened on the Restore page.
        archive: Option<String>,
        active: Active,
        log_seen: usize,
        last_phase: String,
    }
    static STATE: Mutex<Option<State>> = Mutex::new(None);
    static PART_RESULT: Mutex<Option<Result<String, String>>> = Mutex::new(None);

    fn with<R>(f: impl FnOnce(&mut State) -> R) -> Option<R> {
        STATE.lock().unwrap_or_else(|p| p.into_inner()).as_mut().map(f)
    }

    // ------------------------------------------------------------ small helpers

    fn main_hwnd() -> Hwnd {
        MAIN.load(Relaxed)
    }

    fn item(id: i32) -> Hwnd {
        // SAFETY: a child of our own window.
        unsafe { GetDlgItem(main_hwnd(), id) }
    }

    fn set_text(id: i32, text: &str) {
        let t = w(text);
        // SAFETY: NUL-terminated text to our own control.
        unsafe { SetWindowTextW(item(id), t.as_ptr()) };
    }

    fn text(id: i32) -> String {
        let h = item(id);
        // SAFETY: the buffer is sized from the control's own length.
        unsafe {
            let n = GetWindowTextLengthW(h).max(0);
            let mut b = vec![0u16; n as usize + 1];
            let got = GetWindowTextW(h, b.as_mut_ptr(), n + 1).max(0) as usize;
            String::from_utf16_lossy(&b[..got])
        }
    }

    /// Reads a password field into zeroized memory and clears the field.
    fn take_secret(id: i32) -> Zeroizing<String> {
        let h = item(id);
        // SAFETY: as in `text`; the UTF-16 buffer is wiped before it is freed.
        let s = unsafe {
            let n = GetWindowTextLengthW(h).max(0);
            let mut b = vec![0u16; n as usize + 1];
            let got = GetWindowTextW(h, b.as_mut_ptr(), n + 1).max(0) as usize;
            let s = String::from_utf16_lossy(&b[..got]);
            b.zeroize();
            s
        };
        set_text(id, "");
        Zeroizing::new(s)
    }

    fn checked(id: i32) -> bool {
        // SAFETY: BM_GETCHECK on our own button.
        unsafe { SendMessageW(item(id), 0xF0, 0, 0) == 1 }
    }

    fn set_check(id: i32, on: bool) {
        // SAFETY: BM_SETCHECK on our own button.
        unsafe { SendMessageW(item(id), 0xF1, on as usize, 0) };
    }

    fn combo_fill(id: i32, items: &[String], select: usize) {
        let h = item(id);
        // SAFETY: combo box messages to our own control, NUL-terminated strings.
        unsafe {
            SendMessageW(h, 0x14B, 0, 0); // CB_RESETCONTENT
            for s in items {
                let t = w(s);
                SendMessageW(h, 0x143, 0, t.as_ptr() as isize); // CB_ADDSTRING
            }
            if !items.is_empty() {
                SendMessageW(h, 0x14E, select.min(items.len() - 1), 0); // CB_SETCURSEL
            }
        }
    }

    fn combo_select(id: i32, i: usize) {
        // SAFETY: CB_SETCURSEL on our own combo box.
        unsafe { SendMessageW(item(id), 0x14E, i, 0) };
    }

    fn combo_sel(id: i32) -> Option<usize> {
        // SAFETY: CB_GETCURSEL on our own combo box.
        let i = unsafe { SendMessageW(item(id), 0x147, 0, 0) };
        (i >= 0).then_some(i as usize)
    }

    fn list_fill(id: i32, items: &[String]) {
        let h = item(id);
        // SAFETY: list box messages to our own control.
        unsafe {
            SendMessageW(h, 0x184, 0, 0); // LB_RESETCONTENT
            for s in items {
                let t = w(s);
                SendMessageW(h, 0x180, 0, t.as_ptr() as isize); // LB_ADDSTRING
            }
        }
    }

    fn list_sel(id: i32) -> Option<usize> {
        // SAFETY: LB_GETCURSEL on our own list box.
        let i = unsafe { SendMessageW(item(id), 0x188, 0, 0) };
        (i >= 0).then_some(i as usize)
    }

    fn list_select(id: i32, i: usize) {
        // SAFETY: LB_SETCURSEL on our own list box.
        unsafe { SendMessageW(item(id), 0x186, i, 0) };
    }

    /// The selected rows of a list that allows several.
    fn list_selected(id: i32) -> Vec<usize> {
        let h = item(id);
        // SAFETY: LB_GETSELCOUNT, then LB_GETSELITEMS into a buffer of that many i32.
        unsafe {
            let n = SendMessageW(h, 0x190, 0, 0).max(0) as usize;
            let mut b = vec![0i32; n];
            let got = SendMessageW(h, 0x191, n, b.as_mut_ptr() as isize).max(0) as usize;
            b.truncate(got);
            b.into_iter().map(|i| i as usize).collect()
        }
    }

    fn redraw(id: i32) {
        // SAFETY: our own control, all of it.
        unsafe { InvalidateRect(item(id), std::ptr::null(), 1) };
    }

    /// A size field: empty is None. Says so and returns Err if it is not a whole number.
    fn megabytes(id: i32) -> Result<Option<u64>, ()> {
        let t = text(id);
        if t.trim().is_empty() {
            return Ok(None);
        }
        t.trim().parse().map(Some).map_err(|_| error("Type the size as a whole number of megabytes."))
    }

    /// A popup's title is the text's own first paragraph when it is short, else `title`.
    fn split<'a>(text: &'a str, title: &'a str) -> (&'a str, &'a str) {
        match text.split_once("\n\n") {
            Some((a, b)) if a.chars().count() < 70 && !a.contains('\n') => (a, b),
            _ => (title, text),
        }
    }

    /// Says something: `kind` 0x10 error, 0x30 warning, 0x40 information.
    fn message(text: &str, kind: u32) {
        let (title, body) = split(text, match kind {
            0x10 => "That did not work",
            0x30 => "Please note",
            _ => "Done",
        });
        // A test drives the real flow and has nobody to close the box.
        if !cfg!(test) {
            style::popup(main_hwnd(), kind, title, body, None);
        }
    }
    fn error(text: &str) {
        message(text, 0x10);
    }
    fn ask(text: &str) -> bool {
        warn(text, "Proceed")
    }
    /// The warning before something changes; true only for the red `proceed` button.
    fn warn(text: &str, proceed: &str) -> bool {
        let (title, body) = split(text, "Please confirm");
        // A test has nobody to answer, so it opens nothing and gets "no".
        !cfg!(test) && style::popup(main_hwnd(), 0x30, title, body, Some(proceed))
    }

    #[cfg(test)]
    mod dialog_tests {
        use super::*;

        /// A box nobody can close would hang the test run, so each call has a time limit.
        #[test]
        fn a_test_build_opens_no_dialog_and_confirms_nothing() {
            let (done, result) = std::sync::mpsc::channel();
            std::thread::spawn(move || {
                message("Finished.", 0x40);
                error("It failed.");
                let _ = done.send([ask("Go on?"), warn("This erases the disk.", "Erase")]);
            });
            let confirmed = result.recv_timeout(std::time::Duration::from_secs(5)).expect("a dialog is waiting for a person");
            assert_eq!(confirmed, [false, false], "a test build must never confirm anything");
        }
    }

    fn log(line: &str) {
        let h = item(ID_LOG);
        let t = w(&format!("{}\r\n", line.replace("\r\n", "\n").replace('\n', "\r\n")));
        // SAFETY: append at the end of our own edit control (EM_SETSEL, EM_REPLACESEL).
        unsafe {
            let n = GetWindowTextLengthW(h);
            SendMessageW(h, 0xB1, n as usize, n as isize);
            SendMessageW(h, 0xC2, 0, t.as_ptr() as isize);
        }
    }

    fn gb(b: u64) -> String {
        if b >= 1_000_000_000 { format!("{:.1} GB", b as f64 / 1e9) } else { format!("{} MB", b / 1_000_000) }
    }

    /// When the running operation began, when its current step began, and the percent
    /// last seen (a drop means a new step, such as verifying after restoring).
    static CLOCK: Mutex<Option<(std::time::Instant, std::time::Instant, f64)>> = Mutex::new(None);

    /// "1 min 05 s", "42 s", "1 h 12 min".
    fn clock(seconds: u64) -> String {
        if seconds >= 3600 {
            format!("{} h {} min", seconds / 3600, seconds % 3600 / 60)
        } else if seconds >= 60 {
            format!("{} min {:02} s", seconds / 60, seconds % 60)
        } else {
            format!("{seconds} s")
        }
    }

    /// " · 2 min 10 s so far · about 5 min left in this step" for the running operation.
    fn timing(percent: Option<f64>) -> String {
        let mut guard = CLOCK.lock().unwrap_or_else(|p| p.into_inner());
        let now = std::time::Instant::now();
        let (began, step, last) = guard.get_or_insert((now, now, 0.0));
        if let Some(p) = percent {
            if p + 1.0 < *last {
                *step = now;
            }
            *last = p;
        }
        let mut text = format!(" · {} so far", clock(began.elapsed().as_secs()));
        if let Some(p) = percent.filter(|p| *p >= 2.0 && *p < 100.0) {
            let spent = step.elapsed().as_secs_f64();
            if spent >= 5.0 {
                text += &format!(" · about {} left in this step", clock((spent * (100.0 - p) / p).round() as u64));
            }
        }
        text
    }

    fn status(line: &str, percent: Option<f64>) {
        // The whole text is in the log; here its first paragraph is enough.
        let line = line.split("\n\n").next().unwrap_or(line);
        let running = with(|s| s.active != Active::None).unwrap_or(false);
        let line = if running { format!("{line}{}", timing(percent)) } else { line.to_string() };
        set_text(ID_STATUS, &line);
        look::set_percent(percent);
    }

    // ------------------------------------------------------------ disks

    fn disk_line(d: &Value) -> String {
        format!(
            "Disk {}  {}  {}  {}{}{}",
            d["number"],
            d["model"].as_str().unwrap_or("?").trim(),
            gb(d["size"].as_u64().unwrap_or(0)),
            env::style_text(d["style"].as_str().unwrap_or(""), d["id"].as_str().unwrap_or(""), d["partitions"].as_array().map_or(0, |p| p.len())),
            if d["system"] == true { if env::is_winpe() { "  [recovery media: protected]" } else { "  [Windows disk: protected]" } } else { "" },
            if d["unprotected"] == true { "  [NOT write-protected: not opened]" } else if d["readonly"] == true { "  [read-only]" } else { "" },
        ) + &match (d["offline"] == true, d["duplicate_of"].as_u64()) {
            (true, Some(n)) => format!("  [OFFLINE: same ID as disk {n}]"),
            (true, None) => "  [OFFLINE]".into(),
            _ => String::new(),
        }
    }

    fn part_line(p: &Value) -> String {
        let letter = p["letter"].as_str().filter(|l| !l.is_empty()).map(|l| format!("{l}:")).unwrap_or_else(|| "  ".into());
        let label = p["label"].as_str().filter(|l| !l.is_empty()).map(|l| format!("\"{l}\"")).unwrap_or_default();
        format!(
            "#{}  {}  {}  {}  {}  {}  at {} MB{}",
            p["number"],
            letter,
            p["type"].as_str().unwrap_or(""),
            p["fs"].as_str().filter(|f| !f.is_empty()).unwrap_or("(no file system)"),
            gb(p["size"].as_u64().unwrap_or(0)),
            label,
            p["offset"].as_u64().unwrap_or(0) >> 20,
            if p["locked"] == true { "  [locked]" } else { "" },
        )
    }

    /// A row for unallocated space in the partition list.
    fn free_line(r: &Value) -> String {
        format!(
            "--  Unallocated  {}  at {} MB  (select it, then Create)",
            gb(r["size"].as_u64().unwrap_or(0)),
            r["offset"].as_u64().unwrap_or(0) >> 20
        )
    }

    /// Why Windows keeps the disk offline, or None when it is online.
    fn offline_text(d: &Value) -> Option<String> {
        if d["offline"] != true {
            return None;
        }
        Some(match d["duplicate_of"].as_u64() {
            Some(n) if d["readonly"] == true => format!("OFFLINE: same disk ID as disk {n}, so it is not opened. To use it: Disks page, Allow writing, then \"Bring the disk online\" (gives it a new ID). To read it unchanged: disconnect disk {n}, then Refresh."),
            Some(n) => format!("OFFLINE: same disk ID as disk {n}. Choose \"Bring the disk online\": it gets a new ID."),
            None => "OFFLINE: its partitions get no drive letter. Choose \"Bring the disk online\".".into(),
        })
    }

    /// A disk's partitions and unallocated regions, in disk order. Unallocated rows
    /// carry "free": true.
    fn rows(d: &Value) -> Vec<Value> {
        let mut rows: Vec<Value> = d["partitions"].as_array().cloned().unwrap_or_default();
        for r in d["free"].as_array().into_iter().flatten() {
            rows.push(json!({"free": true, "offset": r["offset"], "size": r["size"]}));
        }
        rows.sort_by_key(|r| r["offset"].as_u64().unwrap_or(0));
        rows
    }

    fn row_line(r: &Value) -> String {
        if r["free"] == true { free_line(r) } else { part_line(r) }
    }

    fn refresh_disks() {
        status("Reading the disks...", None);
        for problem in ops::mount_read_only() {
            log(&problem);
        }
        let disks: Vec<Value> = ops::layout().as_array().cloned().unwrap_or_default();
        let lines: Vec<String> = disks.iter().map(disk_line).collect();
        let keep = |id: i32| combo_sel(id).unwrap_or(0);
        let (b, r, cs, cd, p) = (keep(ID_B_DISK), keep(ID_R_DISK), keep(ID_C_SRC), keep(ID_C_DST), keep(ID_P_DISK));
        combo_fill(ID_B_DISK, &lines, b);
        combo_fill(ID_R_DISK, &lines, r);
        combo_fill(ID_C_SRC, &lines, cs);
        combo_fill(ID_C_DST, &lines, if lines.len() > 1 && cd == cs { (cs + 1) % lines.len() } else { cd });
        combo_fill(ID_P_DISK, &lines, p);
        let protected: Vec<String> = disks.iter().filter(|d| d["readonly"] == true).map(disk_line).collect();
        combo_fill(ID_D_WRITE, &protected, 0);
        with(|s| s.disks = disks);
        fill_partitions();
        files::fill();
        look::disks_changed();
        data_line();
        status("Ready.", None);
    }

    /// Disks start write protected in the recovery environment. This is the one way to
    /// lift that for a disk that is to be written.
    fn allow_writing() {
        if busy() {
            return;
        }
        if !env::is_winpe() {
            return error("Disks are only write-protected in the recovery environment.");
        }
        let protected: Vec<Value> = with(|s| s.disks.iter().filter(|d| d["readonly"] == true).cloned().collect()).unwrap_or_default();
        let Some(d) = combo_sel(ID_D_WRITE).and_then(|i| protected.get(i)) else { return error("No disk is write-protected.") };
        let Some(number) = d["number"].as_u64() else { return };
        let copy = match (d["offline"] == true, d["duplicate_of"].as_u64()) {
            (true, Some(n)) => format!("\n\nIt has the same disk ID as disk {n}. It stays offline until you choose \"Bring the disk online\" on the Partitions page."),
            _ => String::new(),
        };
        if !warn(&format!("Allow writing to disk {number}?\n\n{}{copy}\n\nWindows then writes to it, also on its own: just mounting an NTFS volume can destroy deleted files on it. Never do this to a disk you want to recover files from. It lasts until restart.", disk_line(d)), "Allow writing") {
            return;
        }
        let done = ops::allow_writing(number as u32, d["instance"].as_str().unwrap_or(""));
        std::thread::sleep(std::time::Duration::from_millis(1500));
        refresh_disks();
        match done {
            Ok(()) => log(&format!("Writing to disk {number} is allowed until restart.")),
            Err(e) => error(&e),
        }
    }

    /// Says so, and returns true, when a disk that is about to be written is protected.
    fn is_protected(d: &Value) -> bool {
        let protected = env::is_winpe() && d["readonly"] == true;
        if protected {
            error(&format!("Disk {} is write-protected. If it may be written, allow that first on the Disks page.", d["number"]));
        }
        protected
    }

    fn disk_of_letter(letter: char) -> Option<Value> {
        let letter = letter.to_ascii_uppercase().to_string();
        with(|s| s.disks.iter().find(|d| d["partitions"].as_array().into_iter().flatten().any(|p| p["letter"] == letter.as_str())).cloned()).flatten()
    }

    fn disk_at(combo: i32) -> Option<Value> {
        let i = combo_sel(combo)?;
        with(|s| s.disks.get(i).cloned()).flatten()
    }

    fn data_line() {
        set_text(
            ID_DATA,
            &match env::data_dir() {
                Ok(d) => format!("Logs and journals: {}", d.display()),
                Err(_) => "No log folder chosen: backups, restores, clones and partition changes refuse to start until one is chosen in the launcher (Log folder).".into(),
            },
        );
    }

    // ------------------------------------------------------------ file dialogs

    /// The common file dialog, loaded at run time so the window still starts without it.
    fn file_dialog(save: bool, filter: &str, title: &str, current: &str) -> Option<String> {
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
        let name: &[u8] = if save { b"GetSaveFileNameW\0" } else { b"GetOpenFileNameW\0" };
        // SAFETY: NUL-terminated names; the function has the documented signature.
        let f = unsafe {
            let m = LoadLibraryW(lib.as_ptr());
            let p = if m == 0 { std::ptr::null() } else { GetProcAddress(m, name.as_ptr()) };
            (!p.is_null()).then(|| std::mem::transmute::<*const c_void, unsafe extern "system" fn(*mut OpenFileName) -> i32>(p))
        };
        let Some(f) = f else {
            error("The file dialog is not available here: type the path into the box instead.");
            return None;
        };
        let filter: Vec<u16> = filter.encode_utf16().collect();
        let title = w(title);
        let ext = w("dsb");
        let mut buf = vec![0u16; 1024];
        for (i, c) in current.encode_utf16().take(1000).enumerate() {
            buf[i] = c;
        }
        let mut o = OpenFileName {
            size: std::mem::size_of::<OpenFileName>() as u32,
            owner: main_hwnd(),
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
            // NOCHANGEDIR | PATHMUSTEXIST, and FILEMUSTEXIST to open, OVERWRITEPROMPT to save.
            flags: 0x8 | 0x800 | if save { 0x2 } else { 0x1000 },
            file_offset: 0,
            ext_offset: 0,
            def_ext: ext.as_ptr(),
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

    const DSB_FILTER: &str = "Dewako Secure Backup (*.dsb)\0*.dsb\0All files\0*.*\0\0";

    // ------------------------------------------------------------ jobs

    fn busy() -> bool {
        let a = with(|s| s.active).unwrap_or(Active::None);
        if a != Active::None {
            error("Another operation is still running. Wait for it to finish, or cancel it first.");
            return true;
        }
        if engine::backup_job().is_some_and(|j| j.running) || ops::clone_status()["running"] == true {
            error("Another operation is still running.");
            return true;
        }
        false
    }

    fn begin(a: Active, what: &str) {
        with(|s| {
            s.active = a;
            s.log_seen = 0;
            s.last_phase.clear();
        });
        log(&format!("--- {what}"));
        status(&format!("{what}: starting..."), Some(0.0));
        // SAFETY: our own button.
        unsafe { EnableWindow(item(ID_CANCEL), 1) };
    }

    fn end(summary: &str, failed: bool) {
        finish(summary, if failed { 0x10 } else { 0x40 });
    }

    /// Ends the running operation; `kind` is `message`'s: 0x10 failed, 0x30 done with
    /// something to note, 0x40 done.
    fn finish(summary: &str, kind: u32) {
        let failed = kind == 0x10;
        let took = CLOCK.lock().unwrap_or_else(|p| p.into_inner()).take().map(|(began, _, _)| began.elapsed().as_secs());
        let summary = &match took {
            Some(t) if t >= 2 => format!("{summary} (took {})", clock(t)),
            _ => summary.to_string(),
        };
        with(|s| s.active = Active::None);
        // SAFETY: our own button.
        unsafe { EnableWindow(item(ID_CANCEL), 0) };
        log(summary);
        status(summary, if failed { None } else { Some(100.0) });
        refresh_disks();
        status(summary, if failed { None } else { Some(100.0) });
        message(summary, kind);
    }

    /// Called twice a second: shows the running operation's progress.
    fn tick() {
        let active = with(|s| s.active).unwrap_or(Active::None);
        match active {
            Active::None => {}
            Active::Job => {
                let Some(j) = engine::backup_job() else { return };
                let seen = with(|s| s.log_seen).unwrap_or(0);
                for l in &j.log[seen.min(j.log.len())..] {
                    log(&format!("  {l}"));
                }
                with(|s| s.log_seen = j.log.len());
                if j.running {
                    let pct = (j.total > 0).then(|| j.done as f64 * 100.0 / j.total as f64);
                    let line = match pct {
                        Some(p) => format!("{} – {}: {:.1}%  ({} of {}, {}/s)", j.title, j.stage, p, gb(j.done), gb(j.total), gb(j.rate as u64)),
                        None => format!("{} – {}  {}", j.title, j.stage, if j.done > 0 { gb(j.done) } else { String::new() }),
                    };
                    status(&line, pct);
                    return;
                }
                let summary = match (&j.error, j.cancelled) {
                    (Some(e), _) => format!("{} failed: {e}", j.title),
                    (None, true) => format!("{} was cancelled.", j.title),
                    (None, false) => format!("{} finished. {}", j.title, result_text(&j.kind, j.result.as_ref())),
                };
                end(&summary, j.error.is_some() || j.cancelled);
            }
            Active::Clone => {
                let c = ops::clone_status();
                let (done, total) = (c["done"].as_u64().unwrap_or(0), c["total"].as_u64().unwrap_or(0));
                let pct = (total > 0).then(|| done as f64 * 100.0 / total as f64);
                let phase = c["phase"].as_str().unwrap_or("").to_string();
                if with(|s| std::mem::replace(&mut s.last_phase, phase.clone())).is_some_and(|old| old != phase) && !phase.is_empty() {
                    log(&format!("  {phase}"));
                }
                if c["running"] == true {
                    status(
                        &format!("Clone {} – {}: {}  ({} of {}, {}/s)", c["title"].as_str().unwrap_or(""), phase, pct.map(|p| format!("{p:.1}%")).unwrap_or_default(), gb(done), gb(total), gb(c["speed"].as_u64().unwrap_or(0))),
                        pct,
                    );
                    return;
                }
                let msg = c["message"].as_str().unwrap_or("").to_string();
                let failed = msg.starts_with("Stopped") || c["bad_bytes"].as_u64().unwrap_or(0) > 0 || c["mismatched"].as_u64().unwrap_or(0) > 0;
                end(&format!("Clone {}: {msg}", c["title"].as_str().unwrap_or("")), failed);
            }
            Active::Partition => {
                if let Some(r) = PART_RESULT.lock().unwrap_or_else(|p| p.into_inner()).take() {
                    match r {
                        Ok(text) => end(&text, false),
                        Err(e) => end(&format!("It failed: {e}"), true),
                    }
                    return;
                }
                let step = ops::partition_step().map(|s| format!("{} ({} s)", s["step"].as_str().unwrap_or(""), s["seconds"])).unwrap_or_else(|| "Working".into());
                status(&format!("Partition change – {step}"), None);
            }
            Active::Plan => plan::tick(),
            Active::Files => files::tick(),
        }
    }

    fn result_text(kind: &str, r: Option<&Value>) -> String {
        let Some(r) = r else { return String::new() };
        match kind {
            "backup" => format!("Archive: {}. Verification: {}", r["paths"], r["verification"]["level"].as_str().or(r["verification"].as_str()).unwrap_or("see the log")),
            "restore" => {
                let mut text = r["verification"]["level"].as_str().unwrap_or("Restored (not verified).").to_string();
                for line in r["done"]["patched"].as_array().into_iter().flatten().chain(r["warnings"].as_array().into_iter().flatten()) {
                    text += &format!(" {}", line.as_str().unwrap_or(""));
                }
                text
            }
            _ => r["summary"].as_str().or(r["level"].as_str()).unwrap_or("").to_string(),
        }
    }

    fn cancel() {
        match with(|s| s.active).unwrap_or(Active::None) {
            Active::Job => {
                if ask("Cancel the running operation?\n\nA cancelled restore leaves the destination disk incomplete; it can be continued from Interrupted jobs or restored again.") {
                    engine::backup_job_cancel();
                    log("  Cancel requested.");
                }
            }
            Active::Clone => {
                if ask("Cancel the clone?\n\nThe target disk is left incomplete and must not be used until a clone finishes.") {
                    ops::clone_cancel();
                    log("  Cancel requested.");
                }
            }
            Active::Partition => {
                message("A partition change cannot be stopped half way: it is finished first.", 0x40);
            }
            Active::Plan => {
                if ask("Pause at the next checked point?\n\nOnly moving a partition can be paused; any other step is finished first. The volume being moved cannot be used until the move is continued from Interrupted jobs.") {
                    ops::plan_pause();
                    log("  Pause requested.");
                }
            }
            Active::Files => {
                if ops::undelete_progress().1 == 0 {
                    message("Reading the file table cannot be stopped. It only reads, and it ends by itself.", 0x40);
                } else if ask("Stop after the file being copied? Files already recovered are kept.") {
                    ops::undelete_stop();
                }
            }
            Active::None => {}
        }
    }

    // ------------------------------------------------------------ backup

    fn backup_browse() {
        if let Some(p) = file_dialog(true, DSB_FILTER, "Save the backup archive as", &text(ID_B_PATH)) {
            set_text(ID_B_PATH, &p);
        }
    }

    fn backup_start() {
        if busy() {
            return;
        }
        let Some(d) = disk_at(ID_B_DISK) else { return error("Choose a disk to back up.") };
        let disk = d["number"].as_u64().unwrap_or(0) as u32;
        let mut path = text(ID_B_PATH).trim().to_string();
        if path.is_empty() {
            return error("Choose where to save the archive (Browse...). It must be on another disk, not on the disk being backed up.");
        }
        if !path.to_lowercase().ends_with(".dsb") {
            path += ".dsb";
            set_text(ID_B_PATH, &path);
        }
        let password = if checked(ID_B_ENC) {
            let (a, b) = (take_secret(ID_B_PW), take_secret(ID_B_PW2));
            if a.is_empty() {
                return error("Type a password, or untick Encrypt.");
            }
            if *a != *b {
                return error("The two passwords differ. Type them again.");
            }
            Some(a)
        } else {
            take_secret(ID_B_PW);
            take_secret(ID_B_PW2);
            None
        };
        if path.chars().next().and_then(disk_of_letter).is_some_and(|d| is_protected(&d)) {
            return;
        }
        let dest = engine::backup_destination(path.clone(), Some(disk), vec![], 0);
        if !dest.errors.is_empty() {
            return error(&dest.errors.join("\n"));
        }
        let compression = match combo_sel(ID_B_COMP).unwrap_or(0) {
            1 => Compression { algorithm: Algorithm::Lz4, level: 0, skip_random: true },
            2 => Compression { algorithm: Algorithm::None, level: 0, skip_random: true },
            _ => Compression { algorithm: Algorithm::Zstd, level: 3, skip_random: true },
        };
        let mut text = format!("Back up {}\nto {}?\n\nThe disk is only read. ", disk_line(&d), path);
        text += if password.is_some() { "The archive will be encrypted with your password. Without the password it cannot be restored." } else { "The archive will NOT be encrypted: anyone who has the file can read what was on the disk." };
        for wn in &dest.warnings {
            text += &format!("\n\nNote: {wn}");
        }
        if !ask(&text) {
            return;
        }
        let req = BackupRequest {
            kind: "disk".into(),
            source: Some(SourceRequest {
                disk,
                disk_id: d["id"].as_str().unwrap_or("").into(),
                whole_disk: true,
                parts: vec![],
                excluded: vec![],
                method: if checked(ID_B_EVERY) { "every".into() } else { "auto".into() },
                raw_allowed: true,
                // No VSS in the recovery environment: volumes are locked instead.
                live: "offline".into(),
                force_dismount: false,
            }),
            files: vec![],
            files_live: String::new(),
            destination: path,
            split_mb: 0,
            description: "Backup from the Dewako recovery environment".into(),
            tags: vec!["recovery".into()],
            compression,
            password: password.as_ref().map(|p| p.to_string()),
            recovery_key: None,
            perf_mode: "auto".into(),
            perf: None,
            on_error: "skip".into(),
            verify: "chunks".into(),
            restore_test: false,
            restore_test_folder: None,
        };
        begin(Active::Job, &format!("Backup of disk {disk}"));
        if let Err(e) = engine::backup_start(req) {
            end(&format!("The backup did not start: {e}"), true);
        }
    }

    // ------------------------------------------------------------ restore

    fn restore_browse() {
        if let Some(p) = file_dialog(false, DSB_FILTER, "Open a backup archive", &text(ID_R_PATH)) {
            set_text(ID_R_PATH, &p);
            restore_open();
        }
    }

    fn restore_open() {
        let path = text(ID_R_PATH).trim().to_string();
        if path.is_empty() {
            return error("Choose an archive first (Browse...).");
        }
        let mut blocked = String::new();
        match engine::archive_open(path.clone()) {
            Ok(i) => {
                blocked = i.restore_blocked.clone().unwrap_or_default();
                let mut t = format!("DSB {}  {:?}  {} in {} file(s)", i.version, i.completeness, gb(i.size), i.parts.len());
                if let Some(m) = &i.manifest {
                    t += &format!("\r\n{}: {} {} ({}-byte sectors, {}), {} partition(s)", m.kind, m.source.model.trim(), gb(m.source.size), m.source.logical_sector, m.source.style, m.partitions.len());
                }
                t += &match (i.encrypted, i.unlocked) {
                    (false, _) => "\r\nNot encrypted.".to_string(),
                    (true, true) => "\r\nEncrypted – unlocked for this session.".to_string(),
                    (true, false) => "\r\nEncrypted – type the password (or the recovery key) and press Unlock.".to_string(),
                };
                for n in i.problems.iter().chain(i.notes.iter()).take(3) {
                    t += &format!("\r\n{n}");
                }
                set_text(ID_R_INFO, &t);
                with(|s| s.archive = Some(path));
            }
            Err(e) => {
                set_text(ID_R_INFO, "");
                with(|s| s.archive = None);
                error(&e);
            }
        }
        set_text(ID_R_PLANTEXT, &blocked);
    }

    fn opened_archive() -> Option<String> {
        let a = with(|s| s.archive.clone()).flatten();
        if a.as_deref() != Some(text(ID_R_PATH).trim()) {
            error("Open the archive first (Open).");
            return None;
        }
        a
    }

    fn restore_unlock() {
        let Some(path) = opened_archive() else { return };
        let secret = take_secret(ID_R_PW);
        if secret.is_empty() {
            return error("Type the archive's password or recovery key.");
        }
        let kind = if checked(ID_R_ISKEY) { "recovery" } else { "password" };
        match engine::archive_unlock(path, secret.to_string(), kind.into()) {
            Ok(_) => restore_open(),
            Err(e) => error(&e),
        }
    }

    fn restore_request() -> Option<RestoreRequest> {
        let archive = opened_archive()?;
        let Some(d) = disk_at(ID_R_DISK) else {
            error("Choose the disk to restore to.");
            return None;
        };
        Some(RestoreRequest {
            archive,
            scope: Scope::Disk { new_identity: checked(ID_R_NEWID) },
            target: d["number"].as_u64().unwrap_or(0) as u32,
            target_id: d["id"].as_str().unwrap_or("").into(),
            verify: checked(ID_R_VERIFY),
            assign_letters: checked(ID_R_LETTERS),
        })
    }

    /// Checks the restore asked for and shows what it would do. Returns that text and the
    /// phrase the engine wants to see before it starts.
    fn restore_plan(req: RestoreRequest) -> Option<(String, String)> {
        match engine::restore_plan(req) {
            Ok(p) => {
                let mut t = format!("Writes {} in {} chunks to {} ({}). Replaced: {}", gb(p.bytes), p.chunks, p.target_model.trim(), gb(p.target_size), if p.overwritten.is_empty() { "nothing (blank disk)".into() } else { p.overwritten.join("; ") });
                for wn in &p.warnings {
                    t += &format!("\r\nWarning: {wn}");
                }
                set_text(ID_R_PLANTEXT, &t);
                log(&format!("Restore plan: {}", t.replace("\r\n", " | ")));
                Some((t, p.confirm))
            }
            Err(e) => {
                set_text(ID_R_PLANTEXT, "");
                error(&e);
                None
            }
        }
    }

    fn restore_start() {
        if busy() {
            return;
        }
        let Some(req) = restore_request() else { return };
        if disk_at(ID_R_DISK).is_some_and(|d| is_protected(&d) || holds_logs(&d)) {
            return;
        }
        let target = req.target;
        let Some((plan, phrase)) = restore_plan(req.clone()) else { return };
        let disk = disk_at(ID_R_DISK).map(|d| disk_line(&d)).unwrap_or_default();
        if !warn(&format!("Erase disk {target} and restore?\n\n{disk}\n\nEVERYTHING on disk {target} is replaced. This cannot be undone.\n\n{plan}"), "Overwrite and restore") {
            return;
        }
        begin(Active::Job, &format!("Restore to disk {target}"));
        // The warning is the confirmation; the engine still checks for its phrase.
        if let Err(e) = engine::restore_start(req, phrase) {
            end(&format!("The restore did not start: {e}"), true);
        }
    }

    fn restore_check_archive() {
        if busy() {
            return;
        }
        let Some(path) = opened_archive() else { return };
        begin(Active::Job, "Archive verification");
        if let Err(e) = engine::archive_validate(path, "chunks".into()) {
            end(&format!("The verification did not start: {e}"), true);
        }
    }

    /// Writes what can still be read from a damaged or unfinished archive into a folder,
    /// as files. Never to a disk.
    fn restore_salvage() {
        if busy() {
            return;
        }
        let Some(path) = opened_archive() else { return };
        // The file dialog is what WinPE has: the folder of the name typed is used.
        let Some(name) = file_dialog(true, "All files\0*.*\0\0", "Salvage into which folder? Go there and type any name", "salvage") else { return };
        let Some(folder) = std::path::Path::new(&name).parent().map(|p| p.display().to_string()) else { return };
        if !ask(&format!("Salvage from this archive into {folder}?\n\nA new folder named SALVAGED-UNVERIFIED is made there. What is in it has not been verified. No disk is restored.")) {
            return;
        }
        begin(Active::Job, "Salvage");
        if let Err(e) = engine::archive_salvage(path, folder) {
            end(&format!("The salvage did not start: {e}"), true);
        }
    }

    /// Whether a disk holds the folder for logs and journals, which must outlive whatever
    /// is done to the disk. Says so when it does.
    fn holds_logs(d: &Value) -> bool {
        let home = env::data_dir().ok().and_then(|p| p.to_string_lossy().chars().next()).map(|c| c.to_ascii_uppercase().to_string());
        let on_it = home.is_some() && d["partitions"].as_array().into_iter().flatten().any(|p| p["letter"].as_str() == home.as_deref());
        if on_it {
            error(&format!("Disk {} holds the log folder ({}:), which is needed to continue after an interruption. Choose a log folder on another disk on the start screen first.", d["number"], home.unwrap_or_default()));
        }
        on_it
    }

    // ------------------------------------------------------------ clone

    fn clone_start() {
        if busy() {
            return;
        }
        let (Some(s), Some(t)) = (disk_at(ID_C_SRC), disk_at(ID_C_DST)) else { return error("Choose both disks.") };
        if is_protected(&t) || holds_logs(&t) {
            return;
        }
        let exact = combo_sel(ID_C_MODE) == Some(1);
        let summary = format!("Erase disk {} and clone?\n\nFrom:  {}\nOnto:  {}\n\nEVERYTHING on disk {} is replaced. This cannot be undone.", t["number"], disk_line(&s), disk_line(&t), t["number"]);
        if !warn(&summary, "Erase it and clone") {
            return;
        }
        let (src, dst) = (s["number"].as_u64().unwrap_or(0) as u32, t["number"].as_u64().unwrap_or(0) as u32);
        begin(Active::Clone, &format!("Clone disk {src} to disk {dst}"));
        let r = ops::clone_start(src, dst, t["id"].as_str().unwrap_or("").into(), "ERASE".into(), checked(ID_C_NEWID), checked(ID_C_VERIFY), if exact { "exact" } else { "smart" });
        if let Err(e) = r {
            end(&format!("The clone did not start: {e}"), true);
        }
    }

    // ------------------------------------------------------------ partitions

    fn fill_partitions() {
        let d = disk_at(ID_P_DISK);
        let parts: Vec<Value> = d.as_ref().map(rows).unwrap_or_default();
        list_fill(ID_P_LIST, &parts.iter().map(row_line).collect::<Vec<_>>());
        let free = d.as_ref().map(|d| {
            let regions = d["free"].as_array().map_or(0, |f| f.len());
            if let Some(why) = offline_text(d) {
                why
            } else if d["style"] == "RAW" {
                "This disk is not initialized: choose Initialize.".to_string()
            } else if regions == 0 {
                "No unallocated space. To make room: Split or Resize an NTFS partition, or Delete one.".to_string()
            } else {
                format!("{regions} unallocated region(s), the largest {} MB. Select one, then Create.", d["largest_free"].as_u64().unwrap_or(0) >> 20)
            }
        });
        set_text(ID_P_FREE, &free.unwrap_or_default());
        with(|s| s.parts = parts);
        redraw(ID_P_MAP);
    }

    fn partition_apply() {
        if busy() {
            return;
        }
        let Some(d) = disk_at(ID_P_DISK) else { return error("Choose a disk.") };
        let (action, label) = ACTIONS[combo_sel(ID_P_ACT).unwrap_or(0).min(ACTIONS.len() - 1)];
        let selected = list_sel(ID_P_LIST).and_then(|i| with(|s| s.parts.get(i).cloned()).flatten());
        // Create goes in the unallocated row selected; with none selected, in the largest.
        let region = match (action, &selected) {
            ("create", Some(r)) if r["free"] == true => Some(r.clone()),
            ("create", Some(_)) => return error("Select an \"Unallocated\" row for Create, not a partition."),
            _ => None,
        };
        let part = if matches!(action, "initialize" | "create" | "online") {
            None
        } else {
            match selected {
                Some(p) if p["free"] == true => return error("That row is unallocated space. Select a partition, or choose Create."),
                Some(p) => Some(p),
                None => return error("Select a partition in the list first."),
            }
        };
        if action == "check" {
            return check_start(part.as_ref());
        }
        let Ok(size_mb) = megabytes(ID_P_SIZE) else { return };
        let fs = ["NTFS", "exFAT", "FAT32"][combo_sel(ID_P_FS).unwrap_or(0).min(2)];
        let style = ["GPT", "MBR"][combo_sel(ID_P_STYLE).unwrap_or(0).min(1)];
        // A protected partition (EFI system, recovery...): the warning says what it is.
        let guarded = part.as_ref().is_some_and(|p| !ops::ordinary_partition(p["type"].as_str().unwrap_or("")));
        let request = json!({
            "action": action,
            "disk": d["number"],
            "id": d["id"],
            "partition": part.as_ref().map(|p| p["number"].clone()),
            "offset": part.as_ref().or(region.as_ref()).map(|p| p["offset"].clone()),
            "size_mb": size_mb,
            "fs": fs,
            "label": text(ID_P_LABEL).trim(),
            "letter": text(ID_P_LETTER).trim().trim_end_matches(':'),
            "style": style,
            // The warning below is the confirmation; the engine still checks for the word.
            "confirm": if guarded { "protected" } else { "yes" },
        });
        let what = match (&part, &region) {
            (Some(p), _) => format!("{label}?\n\nDisk {}, partition {}", d["number"], part_line(p)),
            (None, Some(r)) => format!("{label}?\n\nDisk {}, Unallocated, {} at {} MB", d["number"], gb(r["size"].as_u64().unwrap_or(0)), r["offset"].as_u64().unwrap_or(0) >> 20),
            (None, None) => format!("{label}?\n\n{}", disk_line(&d)),
        };
        let mut note = match action {
            "format" | "delete" => "\n\nEVERY FILE on it is lost. This cannot be undone.".to_string(),
            "initialize" => "\n\nEVERYTHING on this disk is lost. This cannot be undone.".to_string(),
            "resize" | "split" => "\n\nHave a backup: a power cut during a resize can destroy data.".to_string(),
            "online" => match d["duplicate_of"].as_u64() {
                Some(n) => format!("\n\nIt gets a new disk ID, so it is no longer an exact copy of disk {n}. Partitions and files stay."),
                None => "\n\nPartitions and files stay.".into(),
            },
            _ => String::new(),
        };
        if guarded {
            note += "\n\nThis is a PROTECTED partition: the computer or its recovery tools may not start without it.";
        }
        if is_protected(&d) {
            return;
        }
        if !ask(&format!("{what}{note}")) {
            return;
        }
        begin(Active::Partition, &format!("Partition change: {action} on disk {}", d["number"]));
        *PART_RESULT.lock().unwrap_or_else(|p| p.into_inner()) = None;
        std::thread::spawn(move || {
            let r = ops::partition_apply(request).map(|_| "The partition change is done.".to_string());
            *PART_RESULT.lock().unwrap_or_else(|p| p.into_inner()) = Some(r);
        });
    }

    fn check_start(part: Option<&Value>) {
        let Some(letter) = part.and_then(|p| p["letter"].as_str()).filter(|l| !l.is_empty()).map(String::from) else {
            return error("This partition has no drive letter. Assign one first, then check it.");
        };
        begin(Active::Partition, &format!("Checking {letter}: with chkdsk"));
        *PART_RESULT.lock().unwrap_or_else(|p| p.into_inner()) = None;
        std::thread::spawn(move || {
            let r = ops::check_volume(&letter, false);
            *PART_RESULT.lock().unwrap_or_else(|p| p.into_inner()) = Some(r);
        });
    }

    // ------------------------------------------------------------ interrupted jobs

    fn refresh_jobs() {
        let mut jobs = engine::backup_interrupted();
        // exFAT resizes that stopped part-way: Continue rolls them back from their undo record.
        for u in ops::exfat_pending().as_array().into_iter().flatten() {
            let mut u = u.clone();
            u["kind"] = "exfat".into();
            jobs.push(u);
        }
        for o in ops::operations_open().as_array().into_iter().flatten() {
            let mut o = o.clone();
            o["kind"] = "operation".into();
            jobs.push(o);
        }
        let mut lines: Vec<String> = jobs
            .iter()
            .map(|j| match j["kind"].as_str() {
                Some("operation") => format!("Partition change  {}  –  {}", j["record"]["summary"].as_str().unwrap_or(""), j["record"]["target"].as_str().unwrap_or("")),
                Some("exfat") => format!("exFAT resize  disk {}  {}  (Continue rolls it back)", j["disk"], j["what"].as_str().unwrap_or("")),
                _ => format!("{}  {}  {}", j["kind"].as_str().unwrap_or(""), j["id"].as_str().unwrap_or(""), j["partial"].as_str().or(j["request"]["archive"].as_str()).unwrap_or("")),
            })
            .collect();
        let c = ops::clone_interrupted();
        let mut t = String::from("Backups and restores can be continued from where they stopped. A restore continues only on the same disk, after its written data is read back and found unchanged.");
        if !c.is_null() {
            t += &format!("\r\nAn interrupted clone was found ({}): its target is incomplete. Start the clone again on the Clone page.", c["title"].as_str().unwrap_or(""));
        }
        if jobs.iter().any(|j| j["kind"] == "exfat") {
            t += "\r\nAn interrupted exFAT resize leaves its volume unmountable until it is rolled back: select it and press Continue.";
        }
        if jobs.iter().any(|j| j["kind"] == "operation") {
            t += "\r\nSelect an interrupted partition change to see what state it is in and what is safe to do.";
        }
        if jobs.is_empty() {
            lines.push("(nothing was interrupted)".into());
        }
        list_fill(ID_J_LIST, &lines);
        set_text(ID_J_TEXT, &t);
        with(|s| s.jobs = std::mem::take(&mut jobs));
    }

    /// What Continue does for an interrupted partition change, if anything.
    fn next_action(j: &Value) -> Option<String> {
        j["assessment"]["actions"].as_array()?.iter().filter_map(|a| a.as_str()).find(|a| *a != "dismiss").map(String::from)
    }

    fn describe_job() {
        let Some(j) = list_sel(ID_J_LIST).and_then(|i| with(|s| s.jobs.get(i).cloned()).flatten()).filter(|j| j["kind"] == "operation") else { return };
        let x = &j["assessment"];
        let next = match next_action(&j).as_deref() {
            Some("resume") => "Continue finishes it.",
            Some("verify") => "Continue checks the result and closes the record.",
            Some("restore-entry") => "Continue puts the partition back in the table where it was.",
            _ => "There is nothing to continue; Close record removes this note.",
        };
        set_text(ID_J_TEXT, &format!("{}{}  {next}", x["explanation"].as_str().unwrap_or(""), if x["safe"] == true { "" } else { "  Do not use the volume as it is." }));
    }

    fn operation_act(j: &Value, action: &str) {
        let resume = action == "resume";
        if resume {
            begin(Active::Plan, "Continue the interrupted partition change");
        }
        match ops::operation_recover(j["record"]["id"].as_str().unwrap_or("").into(), action.into()) {
            Ok(_) if resume => {}
            Err(e) if resume => end(&format!("It did not continue: {e}"), true),
            Ok(t) => {
                message(&t, 0x40);
                refresh_disks();
                refresh_jobs();
            }
            Err(e) => error(&e),
        }
    }

    /// Closes the note of an interrupted partition change without touching the disk.
    fn close_job() {
        if busy() {
            return;
        }
        let Some(j) = list_sel(ID_J_LIST).and_then(|i| with(|s| s.jobs.get(i).cloned()).flatten()).filter(|j| j["kind"] == "operation") else {
            return error("Select an interrupted partition change first. Only those records are closed here.");
        };
        let what = if j["assessment"]["safe"] == true {
            "Close this record? Nothing on the disk changes."
        } else {
            "Close this record without finishing the change?\n\nThe volume stays as it is now, which is NOT safe to use, and the change can then no longer be continued."
        };
        if ask(what) {
            operation_act(&j, "dismiss");
        }
    }

    fn continue_job() {
        if busy() {
            return;
        }
        let Some(j) = list_sel(ID_J_LIST).and_then(|i| with(|s| s.jobs.get(i).cloned()).flatten()) else {
            return error("Select an interrupted job first.");
        };
        if j["kind"] == "operation" {
            let Some(action) = next_action(&j) else {
                return error(j["assessment"]["explanation"].as_str().unwrap_or("There is nothing to continue."));
            };
            let what = match action.as_str() {
                "resume" => "Continue this change from its last checked point? Keep the drive connected.",
                "restore-entry" => "Put the partition back in the table exactly where it was?",
                _ => "Check the result now? Nothing on the disk changes.",
            };
            if ask(what) {
                operation_act(&j, &action);
            }
            return;
        }
        let id = j["id"].as_str().unwrap_or("").to_string();
        if j["kind"] == "exfat" {
            if !ask(&format!("Roll back the {} on disk {}?\n\nThe saved file system sectors are written back, so the volume is exactly as it was before the resize.", j["what"].as_str().unwrap_or("exFAT resize"), j["disk"])) {
                return;
            }
            match ops::exfat_rollback(&id) {
                Ok(text) => {
                    message(&text, 0x40);
                }
                Err(e) => error(&e),
            }
            return refresh_jobs();
        }
        let pw = take_secret(ID_J_PW);
        if j["kind"] == "backup" {
            begin(Active::Job, "Continue backup");
            if let Err(e) = engine::backup_resume(id, (!pw.is_empty()).then(|| pw.to_string())) {
                end(&format!("The backup did not continue: {e}"), true);
            }
        } else {
            let archive = j["request"]["archive"].as_str().unwrap_or("").to_string();
            if let Ok(i) = engine::archive_open(archive.clone())
                && i.encrypted
                && !i.unlocked
            {
                if pw.is_empty() {
                    return error("The archive is encrypted: type its password first.");
                }
                if let Err(e) = engine::archive_unlock(archive, pw.to_string(), "password".into()) {
                    return error(&e);
                }
            }
            if !ask(&format!("Continue the restore to disk {}?\n\nThe data already written is read back first; if it changed, the restore is refused and must be started again.", j["request"]["target"])) {
                return;
            }
            begin(Active::Job, "Continue restore");
            if let Err(e) = engine::restore_resume(id) {
                end(&format!("The restore did not continue: {e}"), true);
            }
        }
    }

    // ------------------------------------------------------------ window

    fn show_page(n: usize) {
        let pages = with(|s| s.pages.clone()).unwrap_or_default();
        for (i, p) in pages.iter().enumerate() {
            for &h in p {
                // SAFETY: our own controls.
                unsafe { ShowWindow(h, if i == n { 5 } else { 0 }) };
            }
        }
        look::PAGE.store(n, Relaxed);
        look::repaint();
        if n == PAGE_JOBS {
            refresh_jobs();
        }
    }

    struct Builder {
        main: Hwnd,
        inst: isize,
        page: Option<usize>,
        pages: Vec<Vec<Hwnd>>,
    }

    impl Builder {
        /// A control at a place of the layout, scaled to the window.
        fn add(&mut self, class: &str, text: &str, style: u32, r: Rect, id: i32, bold: bool) -> Hwnd {
            self.put(class, text, style, place(r), id, bold)
        }
        /// A control at a place in pixels.
        fn put(&mut self, class: &str, text: &str, style: u32, r: Rect, id: i32, bold: bool) -> Hwnd {
            let (c, t) = (w(class), w(text));
            // SAFETY: valid class and text; the parent exists.
            let h = unsafe { CreateWindowExW(0, c.as_ptr(), t.as_ptr(), 0x4000_0000 | style, r.left, r.top, r.width(), r.height(), self.main, id as isize, self.inst, std::ptr::null()) };
            // SAFETY: WM_SETFONT on a window just made.
            unsafe { SendMessageW(h, 0x30, style::font(14, bold) as usize, 1) };
            match self.page {
                Some(p) => self.pages[p].push(h),
                // SAFETY: always-visible controls.
                None => unsafe {
                    ShowWindow(h, 5);
                },
            }
            h
        }
        fn label(&mut self, text: &str, x: i32, y: i32, wd: i32) {
            self.add("STATIC", text, 0, Rect::new(x, y + 5, wd, 22), 0, false);
        }
        fn note(&mut self, id: i32, text: &str, x: i32, y: i32, wd: i32, ht: i32) {
            self.add("STATIC", text, 0x80, Rect::new(x, y, wd, ht), id, false); // SS_NOPREFIX
        }
        fn button(&mut self, text: &str, x: i32, y: i32, wd: i32, ht: i32, id: i32) {
            let h = self.add("BUTTON", text, 0x1_0000 | 0xB, Rect::new(x, y, wd, ht), id, false); // BS_OWNERDRAW
            style::style_button(h);
        }
        fn main_button(&mut self, text: &str, x: i32, y: i32, wd: i32, id: i32) {
            self.button(text, x, y, wd, 36, id);
        }
        fn check(&mut self, text: &str, x: i32, y: i32, wd: i32, id: i32) {
            let h = self.add("BUTTON", text, 0x1_0000 | 3, Rect::new(x, y, wd, 24), id, false);
            style::style_check(h);
        }
        /// The rounded box a text field or list sits in. Returns it in pixels.
        fn field(&mut self, r: Rect) -> Rect {
            let r = place(r);
            look::add_field(self.page, r);
            r
        }
        fn edit(&mut self, x: i32, y: i32, wd: i32, id: i32, password: bool) {
            let r = self.field(Rect::new(x, y, wd, 28));
            let h = self.put("EDIT", "", 0x1_0000 | 0x80 | if password { 0x20 } else { 0 }, r.inset(px(8), (r.height() - px(19)) / 2), id, false);
            style::field(h);
        }
        fn combo(&mut self, x: i32, y: i32, wd: i32, id: i32) {
            // CBS_DROPDOWNLIST | CBS_OWNERDRAWFIXED | CBS_HASSTRINGS
            let h = self.add("COMBOBOX", "", 0x1_0000 | 3 | 0x10 | 0x200 | 0x20_0000, Rect::new(x, y, wd, 320), id, false);
            style::style_combo(h, 28);
        }
        /// `more`: further list box styles.
        fn list(&mut self, x: i32, y: i32, wd: i32, ht: i32, id: i32, more: u32) {
            let r = self.field(Rect::new(x, y, wd, ht));
            // LBS_NOTIFY | LBS_OWNERDRAWFIXED | LBS_HASSTRINGS | LBS_NOINTEGRALHEIGHT
            let h = self.put("LISTBOX", "", 0x1_0000 | 1 | 0x10 | 0x40 | 0x100 | 0x20_0000 | more, r.inset(px(4), px(4)), id, false);
            style::field(h);
        }
        /// A disk map: drawn by `plan::draw_map` (SS_OWNERDRAW), clickable (SS_NOTIFY).
        fn map(&mut self, x: i32, y: i32, wd: i32, ht: i32, id: i32) {
            self.add("STATIC", "", 0xD | 0x100, Rect::new(x, y, wd, ht), id, false);
        }
        fn text_box(&mut self, x: i32, y: i32, wd: i32, ht: i32, id: i32) {
            let r = self.field(Rect::new(x, y, wd, ht));
            let h = self.put("EDIT", "", 4 | 0x40 | 0x800 | 0x20_0000 | 0x1_0000, r.inset(px(8), px(4)), id, false);
            style::field(h);
            // An edit box stops taking text at 30,000 characters and says nothing: the
            // reasons for failed files must all fit. EM_SETLIMITTEXT.
            // SAFETY: the control just created.
            unsafe { SendMessageW(h, 0xC5, 4 << 20, 0) };
        }
    }

    // Page area: x 200..1000, y 80..520. Labels at L, fields at F.
    const L: i32 = 204;
    const F: i32 = 360;

    fn build(main: Hwnd, inst: isize) -> Vec<Vec<Hwnd>> {
        let mut b = Builder { main, inst, page: None, pages: vec![vec![]; PAGES.len()] };
        // Tabs, as wide as their names.
        let probe = style::Canvas::new(1, 1, 0);
        let wide: Vec<i32> = PAGES.iter().map(|n| probe.measure(n, style::font(13, true), 2000, style::LEFT).0 * 100 / px(100) + 32).collect();
        drop(probe);
        let (total, mut x) = (wide.iter().sum::<i32>(), 188);
        for (i, name) in PAGES.iter().enumerate() {
            let wd = wide[i] * (812 - 5 * (PAGES.len() as i32 - 1)) / total;
            b.button(name, x, 9, wd, 34, NAV + i as i32);
            x += wd + 5;
        }
        b.note(ID_DATA, "", 190, 48, 806, 20);

        // Sidebar
        for i in 0..look::DRIVES as i32 {
            b.button("", 8, 100 + i * 66, 164, 60, ID_SIDE + i);
        }
        b.button("Refresh", 8, 620, 164, 32, ID_D_REFRESH);
        b.combo(8, 678, 164, ID_THEME);

        // Progress (always shown)
        b.note(ID_STATUS, "Ready.", 202, 564, 650, 38);
        b.add("STATIC", "", 0xD, Rect::new(202, 604, 650, 16), ID_BAR, false);
        b.button("Cancel", 870, 594, 116, 32, ID_CANCEL);
        // SAFETY: our own button, disabled until something runs.
        unsafe { EnableWindow(item_of(main, ID_CANCEL), 0) };
        b.text_box(202, 632, 784, 64, ID_LOG);

        // 0 Disks
        b.page = Some(0);
        b.note(0, "Every disk and partition found. Protected disks are never written. Click a partition to change it.", 202, 80, 780, 22);
        let cards = b.add("STATIC", "", 0xD | 0x100 | 0x20_0000, Rect::new(200, 104, 790, 378), ID_D_CARDS, false);
        look::style_cards(cards);
        b.label("Write-protected disk:", 202, 492, 160);
        b.combo(362, 492, 450, ID_D_WRITE);
        b.button("Allow writing...", 826, 491, 160, 30, ID_D_ALLOW);

        // 1 Back up
        b.page = Some(1);
        b.label("Disk to back up:", L, 80, 150);
        b.combo(F, 80, 630, ID_B_DISK);
        b.label("Save the archive as:", L, 120, 150);
        b.edit(F, 120, 500, ID_B_PATH, false);
        b.button("Browse...", 870, 119, 120, 30, ID_B_BROWSE);
        b.label("Compression:", L, 160, 150);
        b.combo(F, 160, 330, ID_B_COMP);
        b.check("Copy every sector (slower; for file systems the engine does not know)", F, 200, 630, ID_B_EVERY);
        b.check("Encrypt the archive with a password", F, 236, 400, ID_B_ENC);
        b.label("Password:", L, 270, 150);
        b.edit(F, 270, 330, ID_B_PW, true);
        b.label("Repeat password:", L, 306, 150);
        b.edit(F, 306, 330, ID_B_PW2, true);
        b.note(0, "Encryption is optional. Without a password the archive is not encrypted and anyone with the file can read the disk's contents. With one, the archive cannot be restored without it. Passwords are never stored or written to the log.", F, 346, 630, 60);
        b.note(0, "The disk is only read; its volumes are locked during the backup. Every stored chunk is read back and checked afterwards.", F, 410, 630, 40);
        b.main_button("Start backup", F, 462, 220, ID_B_START);

        // 2 Restore
        b.page = Some(2);
        b.label("Archive (.dsb):", L, 80, 150);
        b.edit(F, 80, 400, ID_R_PATH, false);
        b.button("Browse...", 770, 79, 106, 30, ID_R_BROWSE);
        b.button("Open", 884, 79, 106, 30, ID_R_OPEN);
        b.note(ID_R_INFO, "", F, 114, 630, 64);
        b.label("Password / key:", L, 182, 150);
        b.edit(F, 182, 300, ID_R_PW, true);
        b.check("It is the recovery key", 672, 184, 190, ID_R_ISKEY);
        b.button("Unlock", 870, 181, 120, 30, ID_R_UNLOCK);
        b.label("Restore to disk:", L, 222, 150);
        b.combo(F, 222, 630, ID_R_DISK);
        b.check("Read the disk back and verify it after writing", F, 258, 630, ID_R_VERIFY);
        b.check("Give the restored disk new identifiers (only if the original disk stays in this PC)", F, 284, 630, ID_R_NEWID);
        b.check("Give the restored volumes drive letters", F, 310, 630, ID_R_LETTERS);
        b.button("Check plan", F, 342, 150, 32, ID_R_PLAN);
        b.button("Verify archive", F + 160, 342, 150, 32, ID_R_CHECK);
        b.button("Salvage...", F + 320, 342, 150, 32, ID_R_SALVAGE);
        b.note(ID_R_PLANTEXT, "", F, 380, 630, 74);
        b.main_button("Start restore", F + 410, 452, 220, ID_R_START);

        // 3 Clone
        b.page = Some(3);
        b.label("Copy from disk:", L, 80, 150);
        b.combo(F, 80, 630, ID_C_SRC);
        b.label("To disk (erased):", L, 120, 150);
        b.combo(F, 120, 630, ID_C_DST);
        b.label("Mode:", L, 160, 150);
        b.combo(F, 160, 630, ID_C_MODE);
        b.check("Read the target back and verify it after copying", F, 200, 630, ID_C_VERIFY);
        b.check("Give the copy new disk identifiers (only if both disks stay in this PC)", F, 226, 630, ID_C_NEWID);
        b.note(0, "Everything on the target disk is replaced. A target that is larger keeps the extra space unallocated; a smaller one works in Smart mode when the partitions fit. The target is taken offline during the copy.", F, 262, 630, 60);
        b.main_button("Start clone", F, 340, 220, ID_C_START);

        // 4 Partitions
        b.page = Some(4);
        b.label("Disk:", L, 80, 150);
        b.combo(F, 80, 630, ID_P_DISK);
        b.map(200, 112, 790, 42, ID_P_MAP);
        b.list(200, 158, 790, 78, ID_P_LIST, 0);
        b.note(ID_P_FREE, "", F, 238, 630, 38);
        b.label("Change:", L, 278, 150);
        b.combo(F, 278, 630, ID_P_ACT);
        b.label("Size (MB):", L, 316, 150);
        b.edit(F, 316, 110, ID_P_SIZE, false);
        b.label("File system:", 490, 316, 90);
        b.combo(584, 316, 110, ID_P_FS);
        b.label("Style:", 714, 316, 50);
        b.combo(768, 316, 90, ID_P_STYLE);
        b.label("Label:", L, 352, 150);
        b.edit(F, 352, 200, ID_P_LABEL, false);
        b.label("Drive letter:", 584, 352, 90);
        b.edit(676, 352, 50, ID_P_LETTER, false);
        b.note(ID_P_HELP, "Size: empty = all of the selected unallocated space (Create); the new size (Resize); the new partition's size (Split). File system and label: Create, Format, Split. Style: Initialize.", F, 386, 630, 60);
        b.main_button("Apply", 790, 466, 200, ID_P_APPLY);

        // 5 Recover files
        b.page = Some(PAGE_FILES);
        b.label("Deleted from:", L, 80, 90);
        b.combo(300, 80, 530, ID_F_FROM);
        b.button("Find deleted files", 840, 79, 150, 30, ID_F_FIND);
        b.label("Contains:", L, 116, 90);
        b.edit(300, 116, 230, ID_F_FILTER, false);
        b.note(ID_F_COUNT, "", 542, 120, 450, 22);
        // LBS_EXTENDEDSEL: several files can be selected.
        b.list(200, 152, 790, 226, ID_F_LIST, 0x800);
        b.label("Save to:", L, 388, 90);
        b.combo(300, 388, 690, ID_F_TO);
        b.note(0, "Files go to a new folder in Dewako_Recovered on that volume, with their old names and folders. It must be on another disk. \"good\" means the space was not reused; it does not prove the content is intact. Finds files that were deleted, not those lost by formatting. On SSDs deleted files are often gone for good.", L, 422, 786, 60);
        b.button("Recover selected", 560, 486, 190, 34, ID_F_SOME);
        b.main_button("Recover all listed", 770, 486, 220, ID_F_ALL);

        // 6 Interrupted jobs
        b.page = Some(PAGE_JOBS);
        b.button("Refresh", 200, 80, 120, 32, ID_J_REFRESH);
        b.list(200, 120, 790, 200, ID_J_LIST, 0);
        b.note(ID_J_TEXT, "", 202, 326, 786, 62);
        b.label("Archive password (if encrypted):", 200, 396, 240);
        b.edit(446, 396, 300, ID_J_PW, true);
        b.main_button("Continue", 760, 392, 110, ID_J_CONTINUE);
        b.button("Close record", 878, 392, 112, 36, ID_J_CLOSE);

        b.pages
    }

    fn item_of(main: Hwnd, id: i32) -> Hwnd {
        // SAFETY: a child of our own window.
        unsafe { GetDlgItem(main, id) }
    }

    fn init_fields() {
        combo_fill(ID_B_COMP, &["Zstandard level 3 (recommended)".into(), "LZ4 (fastest, larger)".into(), "None (stored)".into()], 0);
        combo_fill(ID_C_MODE, &["Smart: used space of known file systems (recommended)".into(), "Exact: every sector, same identifiers".into()], 0);
        combo_fill(ID_P_ACT, &ACTIONS.iter().map(|a| a.1.to_string()).collect::<Vec<_>>(), 1);
        combo_fill(ID_P_FS, &["NTFS".into(), "exFAT".into(), "FAT32".into()], 0);
        combo_fill(ID_P_STYLE, &["GPT".into(), "MBR".into()], 0);
        combo_fill(ID_THEME, &["Light".into(), "Dark".into()], usize::from(style::is_dark()));
        set_check(ID_R_VERIFY, true);
        // Off: a restore or clone usually replaces the original disk, and keeping its
        // identifiers is what keeps Windows on it starting.
        set_check(ID_R_NEWID, false);
        set_check(ID_C_VERIFY, true);
        set_check(ID_C_NEWID, false);
    }

    fn running() -> bool {
        with(|s| s.active).unwrap_or(Active::None) != Active::None
    }

    unsafe extern "system" fn proc_(h: Hwnd, msg: u32, wp: usize, lp: isize) -> isize {
        match msg {
            0x111 => {
                let (id, code) = ((wp & 0xFFFF) as i32, (wp >> 16) & 0xFFFF);
                // An owner-drawn button also reports double clicks (5): one click is enough.
                // For lists, 5 is only the loss of the focus.
                if code == 5 {
                    return 0;
                }
                match id {
                    i if (ID_SIDE..ID_SIDE + look::DRIVES as i32).contains(&i) => look::choose_drive((i - ID_SIDE) as usize),
                    ID_D_CARDS => look::cards_click(),
                    ID_THEME if code == 1 => {
                        style::set_dark(combo_sel(ID_THEME) == Some(1));
                        look::repaint();
                    }
                    i if i == NAV + TAB_ABOUT as i32 => about::show(h, env::PRODUCT, env::VERSION),
                    i if (NAV..NAV + PAGES.len() as i32).contains(&i) => show_page((i - NAV) as usize),
                    ID_CANCEL => cancel(),
                    ID_D_REFRESH => refresh_disks(),
                    ID_D_ALLOW => allow_writing(),
                    ID_B_BROWSE => backup_browse(),
                    ID_B_START => backup_start(),
                    ID_R_BROWSE => restore_browse(),
                    ID_R_OPEN => restore_open(),
                    ID_R_UNLOCK => restore_unlock(),
                    ID_R_PLAN => {
                        if let Some(req) = restore_request() {
                            restore_plan(req);
                        }
                    }
                    ID_R_CHECK => restore_check_archive(),
                    ID_R_SALVAGE => restore_salvage(),
                    ID_R_START => restore_start(),
                    ID_C_START => clone_start(),
                    ID_P_DISK if code == 1 => fill_partitions(), // CBN_SELCHANGE
                    ID_P_LIST if code == 1 => redraw(ID_P_MAP), // LBN_SELCHANGE
                    ID_P_MAP => plan::map_click(),
                    ID_P_APPLY => partition_apply(),
                    ID_F_FIND => files::search(),
                    ID_F_FILTER if code == 0x300 => files::filter(), // EN_CHANGE
                    ID_F_SOME => files::recover(false),
                    ID_F_ALL => files::recover(true),
                    ID_J_LIST if code == 1 => describe_job(),
                    ID_J_CLOSE => close_job(),
                    ID_J_REFRESH => refresh_jobs(),
                    ID_J_CONTINUE => continue_job(),
                    _ => {}
                }
                0
            }
            0x113 => {
                tick();
                0
            }
            0x2B => {
                // SAFETY: WM_DRAWITEM carries a DRAWITEMSTRUCT that outlives the message.
                look::draw_item(unsafe { &*(lp as *const DrawItem) });
                1
            }
            0x2C => {
                style::measure_item(lp);
                1
            }
            0x0F => {
                look::paint_main(h);
                0
            }
            0x14 => 1, // WM_ERASEBKGND: WM_PAINT covers everything
            // WM_CTLCOLOREDIT, LISTBOX, BTN, STATIC. Labels are muted, as in the app.
            0x133..=0x135 | 0x138 => {
                // SAFETY: the control that asks.
                let id = unsafe { GetDlgCtrlID(lp) };
                style::control_color(wp as isize, lp, msg == 0x138 && !matches!(id, ID_STATUS | ID_LOG), id == ID_DATA)
            }
            0x20A if look::PAGE.load(Relaxed) == 0 => {
                look::scroll(-(i32::from((wp >> 16) as u16 as i16)) * px(60) / 120);
                0
            }
            0x10 => {
                if running() {
                    error("An operation is still running. Wait for it to finish, or cancel it, before closing this window.");
                    return 0;
                }
                // SAFETY: default handling destroys the window.
                unsafe { DefWindowProcW(h, msg, wp, lp) }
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
        let size = style::start();
        let class = w("DewakoRecovery");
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
                background: 0,
                menu: std::ptr::null(),
                class_name: class.as_ptr(),
                icon_sm: 0,
            };
            RegisterClassExW(&wc);
            style::set_dark(std::env::var("DEWAKO_THEME").is_ok_and(|t| t == "dark"));
            let title = w(&format!("{} {} – Recovery storage", env::PRODUCT, env::VERSION));
            let main = CreateWindowExW(0x0001_0000, class.as_ptr(), title.as_ptr(), 0x02CA_0000, 0x8000_0000u32 as i32, 0x8000_0000u32 as i32, size.0, size.1, 0, 0, inst, std::ptr::null());
            MAIN.store(main, Relaxed);
            // Shown first: the layout is fitted to the size the window gets.
            ShowWindow(main, if env::is_winpe() { 3 } else { 1 });
            let mut r = Rect::default();
            GetClientRect(main, &mut r);
            style::fit((r.width(), r.height()), look::BASE, look::SIDE);
            let pages = build(main, inst);
            *STATE.lock().unwrap_or_else(|p| p.into_inner()) = Some(State { pages, disks: vec![], parts: vec![], jobs: vec![], found: files::Found::default(), archive: None, active: Active::None, log_seen: 0, last_phase: String::new() });
            init_fields();
            env::log("session-start", json!({ "program": "recovery-gui", "facts": env::session_facts() }));
            show_page(0);
            refresh_disks();
            SetTimer(main, 1, 500, std::ptr::null());
            if ops::operations_open().as_array().is_some_and(|o| !o.is_empty()) {
                show_page(PAGE_JOBS);
                message("A partition change was interrupted. Look at Interrupted jobs and finish it before using that disk.", 0x30);
            }
            let mut m = Msg { hwnd: 0, message: 0, wparam: 0, lparam: 0, time: 0, pt: [0, 0], private: 0 };
            while GetMessageW(&mut m, 0, 0, 0) > 0 {
                if IsDialogMessageW(main, &m) == 0 {
                    TranslateMessage(&m);
                    DispatchMessageW(&m);
                }
            }
        }
    }
}
