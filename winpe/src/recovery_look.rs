//! How the recovery window looks: the desktop app's sidebar with its drives, the tabs,
//! the cards, and disks drawn as rows of partitions. Only drawing and what a click on
//! those drawings selects; no disk is read or written here.
use super::style::{self, draw_button, emoji, font, mix, paint, paint_item, place, px, theme, Canvas, DrawItem, Fill, Look, Rect, CENTER, LEFT};
use super::*;
use std::sync::atomic::{AtomicI32, AtomicUsize};

/// The layout is written for this size (a 1024x768 screen) and scaled to the window.
pub(super) const BASE: (i32, i32) = (1008, 712);
pub(super) const SIDE: i32 = 188;
/// Drives shown in the sidebar.
pub(super) const DRIVES: usize = 6;

const ICONS: [&str; PAGES.len()] = ["💽", "💾", "⏪", "🧬", "🧩", "♻", "⏳"];

pub(super) static PAGE: AtomicUsize = AtomicUsize::new(0);
static DRIVE: AtomicUsize = AtomicUsize::new(0);
static PERCENT: AtomicI32 = AtomicI32::new(0);
static SCROLL: AtomicI32 = AtomicI32::new(0);

/// The rounded boxes text fields and lists sit in, with the page they are on.
static FIELDS: Mutex<Vec<(Option<usize>, Rect)>> = Mutex::new(Vec::new());

pub(super) fn add_field(page: Option<usize>, r: Rect) {
    FIELDS.lock().unwrap_or_else(|p| p.into_inner()).push((page, r));
}

fn disks() -> Vec<Value> {
    with(|s| s.disks.clone()).unwrap_or_default()
}

/// The accent of the drive chosen in the sidebar.
fn accent() -> u32 {
    disks().get(DRIVE.load(Relaxed)).and_then(|d| d["number"].as_u64()).map_or(theme().series, style::drive_accent)
}

/// A card: rounded, thinly bordered, with the drive's accent along its top.
fn card(c: &mut Canvas, r: &Rect, accent: u32) {
    let t = theme();
    let edge = mix(accent, t.line, 0.45);
    c.round(r, px(12), Fill::Solid(accent), None);
    let below = Rect { top: r.top + px(3), ..*r };
    c.round(&below, px(11), Fill::Solid(t.card), Some((1, edge)));
    // The accent only shows along the top.
    c.round(&Rect { top: r.top + px(3), bottom: r.top + px(14), left: r.left + 1, right: r.right - 1 }, px(9), Fill::Solid(t.card), None);
}

/// The window's ground: sidebar, brand, cards and the boxes around text fields.
pub(super) fn paint_main(h: Hwnd) {
    let t = theme();
    paint(h, t.bg, |c| {
        let side = px(SIDE - 8);
        c.round(&Rect { left: 0, top: 0, right: side, bottom: c.h }, 0, Fill::Solid(t.card), None);
        c.round(&Rect { left: side, top: 0, right: side + 1, bottom: c.h }, 0, Fill::Solid(t.line), None);
        let brand = place(Rect::new(8, 8, 164, 42));
        c.round(&brand, px(12), Fill::Across(0x1f4fd1, 0x7a3fd0), None);
        c.text("💽", &Rect { left: brand.left + px(6), right: brand.left + px(26), ..brand }, emoji(13), 0xffffff, LEFT);
        c.text(env::PRODUCT, &Rect { left: brand.left + px(25), ..brand }, font(12, true), 0xffffff, LEFT);
        let edition = format!("v{} · {}", env::VERSION, if env::is_winpe() { "Recovery Environment" } else { "Windows" });
        c.text(&edition, &place(Rect::new(10, 53, 166, 18)), font(11, false), t.muted, LEFT);
        credit(c, &place(Rect::new(6, 640, 168, 18)));
        c.text("Theme", &place(Rect::new(10, 660, 100, 18)), font(12, false), t.muted, LEFT);

        let a = accent();
        card(c, &place(Rect::new(188, 70, 812, 456)), a);
        card(c, &place(Rect::new(188, 534, 812, 170)), a);
        c.text("Progress", &place(Rect::new(202, 542, 200, 20)), font(14, true), mix(a, t.ink, 0.55), LEFT);
        let page = PAGE.load(Relaxed);
        for (p, r) in FIELDS.lock().unwrap_or_else(|p| p.into_inner()).iter() {
            if p.is_none_or(|p| p == page) {
                c.round(r, px(8), Fill::Solid(t.bg), Some((1, t.line)));
            }
        }
    });
}

/// The author credit, in the app's run of colours.
fn credit(c: &mut Canvas, r: &Rect) {
    const COLORS: [u32; 10] = [0xff3b6b, 0xff7a18, 0xf0a000, 0x9bb800, 0x2ecc71, 0x00b2c1, 0x2f7fe0, 0x6a5cff, 0x9a5ce0, 0xff4fd8];
    let text = "Dewako Storage Suite by Shuaib Hunzai";
    let mut size = 10;
    while size > 7 && c.measure(text, font(size, true), 4000, LEFT).0 > r.width() {
        size -= 1;
    }
    let f = font(size, true);
    let start = r.left + (r.width() - c.measure(text, f, 4000, LEFT).0).max(0) / 2;
    let n = text.chars().count();
    let mut before = String::new();
    for (i, ch) in text.chars().enumerate() {
        // Measured with a mark after it: trailing spaces are not counted.
        let x = start + c.measure(&format!("{before}|"), f, 4000, LEFT).0 - c.measure("|", f, 4000, LEFT).0;
        let at = i as f32 / n as f32 * (COLORS.len() - 1) as f32;
        let color = mix(COLORS[(at as usize + 1).min(COLORS.len() - 1)], COLORS[at as usize], at.fract());
        c.text(&ch.to_string(), &Rect { left: x, right: x + px(30), ..*r }, f, color, LEFT & !0x8000);
        before.push(ch);
    }
}

/// Draws whatever owner-drawn control asks for it.
pub(super) fn draw_item(d: &DrawItem) {
    if matches!(d.kind, 2 | 3) {
        return style::draw_row(d);
    }
    match d.id as i32 {
        i if (NAV..NAV + PAGES.len() as i32).contains(&i) => tab(d, (i - NAV) as usize),
        i if (ID_SIDE..ID_SIDE + DRIVES as i32).contains(&i) => side_drive(d, (i - ID_SIDE) as usize),
        ID_BAR => bar(d),
        ID_D_CARDS => cards(d),
        ID_P_MAP => plan::draw_map(d),
        ID_A_VIEW => about(d),
        ID_ABOUT => draw_button(d, if PAGE.load(Relaxed) == PAGE_ABOUT { Look::Primary } else { Look::Plain }, false),
        ID_B_START | ID_F_ALL | ID_J_CONTINUE | ID_F_FIND => draw_button(d, Look::Primary, true),
        ID_R_START | ID_C_START | ID_P_APPLY => draw_button(d, Look::Danger, true),
        _ => draw_button(d, Look::Plain, false),
    }
}

fn tab(d: &DrawItem, i: usize) {
    let t = theme();
    let on = PAGE.load(Relaxed) == i;
    paint_item(d, t.bg, |c, r| {
        let a = accent();
        let hot = style::is_hot(d.hwnd);
        let ground = if on { mix(a, t.bg, 0.20) } else if hot { mix(t.ink, t.bg, 0.06) } else { t.bg };
        let edge = if on || d.state & 0x10 != 0 { a } else { t.line };
        if on {
            c.round(&r, px(8), Fill::Solid(a), None);
            c.round(&Rect { bottom: r.bottom - px(3), ..r }, px(8), Fill::Solid(ground), Some((1, a)));
        } else {
            c.round(&r, px(8), Fill::Solid(ground), Some((1, edge)));
        }
        let name = PAGES[i];
        let icon = px(19);
        let w = c.measure(name, font(13, on), 2000, LEFT).0 + icon;
        let x = (r.width() - w).max(0) / 2;
        c.text(ICONS[i], &Rect { left: x, right: x + icon, ..r }, emoji(12), mix(a, t.ink, 0.6), LEFT & !0x8000);
        c.text(name, &Rect { left: x + icon, right: r.right, ..r }, font(13, on), t.ink, LEFT);
    });
}

fn used(p: &Value) -> Option<(u64, f64)> {
    let (size, free) = (p["size"].as_u64()?, p["free"].as_u64()?);
    (size > 0 && free <= size).then(|| (size - free, (size - free) as f64 * 100.0 / size as f64))
}

/// A thin bar, filled to `percent`.
fn gauge(c: &mut Canvas, r: &Rect, percent: f64, color: u32) {
    let t = theme();
    c.round(r, r.height() / 2, Fill::Solid(t.line), None);
    let w = (f64::from(r.width()) * percent.clamp(0.0, 100.0) / 100.0).round() as i32;
    if w > 0 {
        c.round(&Rect { right: r.left + w.max(r.height()), ..*r }, r.height() / 2, Fill::Solid(color), None);
    }
}

fn side_drive(d: &DrawItem, i: usize) {
    let t = theme();
    let Some(disk) = disks().get(i).cloned() else { return };
    let a = style::drive_accent(disk["number"].as_u64().unwrap_or(0));
    let on = DRIVE.load(Relaxed) == i;
    paint_item(d, t.card, |c, r| {
        let ground = mix(a, t.card, if on { 0.22 } else if style::is_hot(d.hwnd) { 0.14 } else { 0.08 });
        c.round(&r, px(8), Fill::Solid(a), None);
        c.round(&Rect { left: px(5), ..r }, px(6), Fill::Solid(ground), Some((1, if on { a } else { mix(a, t.line, 0.35) })));
        let x = px(12);
        let w = r.right - x - px(8);
        c.text(disk["model"].as_str().unwrap_or("?").trim(), &Rect::new(x, px(4), w, px(18)), font(12, false), t.ink, LEFT);
        let letters: Vec<String> = disk["partitions"].as_array().into_iter().flatten().filter_map(|p| p["letter"].as_str().filter(|l| !l.is_empty())).map(|l| format!("{l}:")).collect();
        let line = format!("Disk {} · {} {}", disk["number"], gb(disk["size"].as_u64().unwrap_or(0)), letters.join(" "));
        c.text(&line, &Rect::new(x, px(21), w, px(15)), font(11, false), t.muted, LEFT);
        let (mut full, mut known) = (0u64, 0u64);
        for p in disk["partitions"].as_array().into_iter().flatten() {
            if let Some((u, _)) = used(p) {
                (full, known) = (full + u, known + p["size"].as_u64().unwrap_or(0));
            }
        }
        let percent = full as f64 * 100.0 / known.max(1) as f64;
        let g = Rect::new(x, px(39), w, px(14));
        c.round(&g, px(5), Fill::Solid(t.line), None);
        if known > 0 {
            c.round(&Rect { right: g.left + ((f64::from(w) * percent / 100.0) as i32).max(px(8)), ..g }, px(5), Fill::Solid(a), None);
        }
        let label = if disk["offline"] == true { "Offline".into() } else if known > 0 { format!("{percent:.0}% used") } else if disk["system"] == true { "Protected".into() } else { "No volumes".to_string() };
        c.text(&label, &g, font(10, true), t.ink, CENTER);
    });
}

pub(super) fn set_percent(p: Option<f64>) {
    let v = p.map_or(0, |p| (p * 10.0).clamp(0.0, 1000.0) as i32);
    if PERCENT.swap(v, Relaxed) != v {
        redraw(ID_BAR);
    }
}

fn bar(d: &DrawItem) {
    let t = theme();
    paint_item(d, t.card, |c, r| {
        let v = f64::from(PERCENT.load(Relaxed)) / 10.0;
        c.round(&r, px(6), Fill::Solid(t.line), None);
        if v > 0.0 {
            let done = Rect { right: ((f64::from(r.width()) * v / 100.0) as i32).max(px(10)), ..r };
            c.round(&done, px(6), if v >= 100.0 { Fill::Solid(t.good) } else { Fill::Across(0x1f4fd1, 0x7a3fd0) }, None);
            c.text(&format!("{v:.0}%"), &r, font(11, true), if v > 52.0 { 0xffffff } else { t.ink }, CENTER);
        }
    });
}

// ---------------------------------------------------------------- partitions

fn is_data(r: &Value) -> bool {
    matches!(r["type"].as_str(), Some("Basic" | "IFS" | "Basic data" | "FAT" | "FAT32" | "FAT32 XINT13" | "XINT13"))
}

/// A partition, or free space, as a block of a disk's row. Tall blocks also say how full
/// the volume is.
pub(super) fn block(c: &mut Canvas, r: &Rect, row: &Value, accent: u32, selected: bool) {
    let t = theme();
    let tall = r.height() > px(52);
    let free = row["free"] == true;
    let text = |v: &Value| v.as_str().filter(|s| !s.is_empty()).map(String::from);
    let edge = if selected { (px(2).max(2), accent) } else { (1, t.line) };
    if free {
        c.round(r, px(8), Fill::Hatch(t.card, mix(t.ink, t.card, 0.08)), Some((edge.0, if selected { accent } else { mix(t.muted, t.card, 0.5) })));
    } else {
        c.round(r, px(8), Fill::Solid(if selected { mix(accent, t.card, 0.18) } else if is_data(row) { t.card } else { mix(t.warn, t.card, 0.10) }), Some(edge));
        if !tall {
            c.round(&Rect { left: r.left + px(6), right: r.right - px(6), top: r.top + 1, bottom: r.top + 1 + px(3) }, px(2), Fill::Solid(if is_data(row) { accent } else { t.warn }), None);
        }
    }
    let (x, w) = (r.left + px(7), r.width() - px(10));
    let letter = text(&row["letter"]).map(|l| format!("{l}: ")).unwrap_or_default();
    let name = if free { "Free".into() } else { format!("{letter}{}", text(&row["label"]).or(text(&row["type"])).unwrap_or_default()) };
    let size = gb(row["size"].as_u64().unwrap_or(0));
    let fs = text(&row["fs"]).or(text(&row["detected"])).unwrap_or_default();
    let line = |n: i32| Rect::new(x, r.top + px(5) + n * px(16), w, px(17));
    c.text(&name, &line(0), font(12, true), t.ink, LEFT);
    c.text(&format!("{size} {fs}"), &line(1), font(11, false), t.muted, LEFT);
    if tall && let Some((full, percent)) = used(row) {
        c.text(&format!("Used {} ({percent:.0}%)", gb(full)), &line(2), font(11, false), t.muted, LEFT);
        gauge(c, &Rect::new(x, r.bottom - px(10), w - px(4), px(5)), percent, accent);
    }
}

const CARD: i32 = 112;
const LEAST: i32 = 76;

/// Every block on the Disks page, as (disk, row, place), before scrolling.
fn blocks(width: i32) -> Vec<(usize, usize, Rect)> {
    let mut out = Vec::new();
    for (i, d) in disks().iter().enumerate() {
        let top = i as i32 * px(CARD);
        let sizes: Vec<u64> = rows(d).iter().map(|r| r["size"].as_u64().unwrap_or(0)).collect();
        for (n, (a, b)) in plan::spans(&sizes, width - px(24), px(LEAST)).into_iter().enumerate() {
            out.push((i, n, Rect { left: px(12) + a, right: px(12) + b - px(4), top: top + px(30), bottom: top + px(CARD - 16) }));
        }
    }
    out
}

/// The Disks page: a card for every disk with its partitions, as on the app's Partitions tab.
fn cards(d: &DrawItem) {
    let t = theme();
    let list = disks();
    paint_item(d, t.card, |c, r| {
        let shift = SCROLL.load(Relaxed);
        if list.is_empty() {
            c.text("No disks found. Load a storage driver on the start screen if the computer's disks are missing.", &r.inset(px(10), px(10)), font(14, false), t.ink, style::WRAP);
        }
        for (i, disk) in list.iter().enumerate() {
            let top = i as i32 * px(CARD) - shift;
            if top > r.bottom || top + px(CARD) < 0 {
                continue;
            }
            let a = style::drive_accent(disk["number"].as_u64().unwrap_or(0));
            card(c, &Rect { left: 0, right: r.right - px(2), top, bottom: top + px(CARD - 8) }, a);
            let title = match offline_text(disk) {
                Some(why) => format!("{}  –  {why}", disk_line(disk)),
                None => disk_line(disk),
            };
            c.text(&title, &Rect::new(px(12), top + px(7), r.width() - px(24), px(20)), font(13, true), mix(a, t.ink, 0.55), LEFT);
        }
        for (i, n, b) in blocks(r.width()) {
            let b = Rect { top: b.top - shift, bottom: b.bottom - shift, ..b };
            if b.bottom > 0 && b.top < r.bottom {
                let disk = &list[i];
                block(c, &b, &rows(disk)[n], style::drive_accent(disk["number"].as_u64().unwrap_or(0)), false);
            }
        }
    });
}

#[repr(C)]
struct ScrollInfo {
    size: u32,
    mask: u32,
    min: i32,
    max: i32,
    page: u32,
    pos: i32,
    track: i32,
}
#[link(name = "user32")]
unsafe extern "system" {
    fn SetScrollInfo(h: Hwnd, bar: i32, i: *const ScrollInfo, redraw: i32) -> i32;
    fn GetScrollInfo(h: Hwnd, bar: i32, i: *mut ScrollInfo) -> i32;
    fn SetWindowLongPtrW(h: Hwnd, index: i32, value: isize) -> isize;
    fn CallWindowProcW(f: isize, h: Hwnd, m: u32, w: usize, l: isize) -> isize;
    fn RedrawWindow(h: Hwnd, r: *const Rect, region: isize, flags: u32) -> i32;
}

/// Scrolls the Disks page by `step` pixels, within its cards.
pub(super) fn scroll(step: i32) {
    let h = item(ID_D_CARDS);
    let mut r = Rect::default();
    // SAFETY: our own control; an out parameter on the stack.
    unsafe { GetClientRect(h, &mut r) };
    let total = disks().len() as i32 * px(CARD);
    let pos = (SCROLL.load(Relaxed) + step).clamp(0, (total - r.height()).max(0));
    SCROLL.store(pos, Relaxed);
    let i = ScrollInfo { size: std::mem::size_of::<ScrollInfo>() as u32, mask: 7, min: 0, max: total.max(1) - 1, page: r.height().max(1) as u32, pos, track: 0 };
    // SAFETY: the vertical scroll bar of our own control (hidden when everything fits).
    unsafe { SetScrollInfo(h, 1, &i, 1) };
    redraw(ID_D_CARDS);
}

static CARDS_PROC: AtomicIsize = AtomicIsize::new(0);

unsafe extern "system" fn cards_proc(h: Hwnd, msg: u32, wp: usize, lp: isize) -> isize {
    if msg == 0x115 {
        let mut i = ScrollInfo { size: std::mem::size_of::<ScrollInfo>() as u32, mask: 0x17, min: 0, max: 0, page: 0, pos: 0, track: 0 };
        // SAFETY: the scroll bar of this control.
        unsafe { GetScrollInfo(h, 1, &mut i) };
        scroll(match wp & 0xFFFF {
            0 => -px(40),
            1 => px(40),
            2 => -(i.page as i32),
            3 => i.page as i32,
            4 | 5 => i.track - SCROLL.load(Relaxed),
            _ => 0,
        });
        return 0;
    }
    // SAFETY: the control's own procedure.
    unsafe { CallWindowProcW(CARDS_PROC.load(Relaxed), h, msg, wp, lp) }
}

pub(super) fn style_cards(h: Hwnd) {
    style::scrolls(h);
    // SAFETY: GWLP_WNDPROC of our own control.
    let old = unsafe { SetWindowLongPtrW(h, -4, cards_proc as *const () as isize) };
    CARDS_PROC.store(old, Relaxed);
}

/// A click on a partition of the Disks page opens it on the Partitions page.
pub(super) fn cards_click() {
    let h = item(ID_D_CARDS);
    let (mut p, mut r) = ([0i32; 2], Rect::default());
    // SAFETY: out parameters on the stack; our own control.
    unsafe {
        GetCursorPos(&mut p);
        ScreenToClient(h, &mut p);
        GetClientRect(h, &mut r);
    }
    let y = p[1] + SCROLL.load(Relaxed);
    if let Some((disk, row, _)) = blocks(r.width()).into_iter().find(|b| p[0] >= b.2.left && p[0] < b.2.right && y >= b.2.top && y < b.2.bottom) {
        choose_drive(disk);
        list_select(ID_P_LIST, row);
        show_page(4);
    }
}

/// Makes a drive the one the pages work on: as the source of a backup or clone and on
/// the partition pages. Never as a target, which is always chosen on its own page.
pub(super) fn choose_drive(i: usize) {
    if busy() {
        return;
    }
    DRIVE.store(i, Relaxed);
    for id in [ID_B_DISK, ID_C_SRC, ID_P_DISK] {
        combo_select(id, i);
    }
    fill_partitions();
    repaint();
}

/// After the disks were read: shows a sidebar button for each.
pub(super) fn disks_changed() {
    let n = disks().len();
    if DRIVE.load(Relaxed) >= n {
        DRIVE.store(0, Relaxed);
    }
    for i in 0..DRIVES {
        // SAFETY: our own buttons.
        unsafe { ShowWindow(item(ID_SIDE + i as i32), if i < n { 5 } else { 0 }) };
    }
    scroll(0);
    repaint();
}

/// Draws the whole window again, controls included.
pub(super) fn repaint() {
    // SAFETY: RDW_INVALIDATE | RDW_ERASE | RDW_ALLCHILDREN of our own window.
    unsafe { RedrawWindow(main_hwnd(), std::ptr::null(), 0, 0x85) };
}

// ---------------------------------------------------------------- about

/// The build information the media was made with (`DewakoSuite\media.id`), if it is here.
fn build_info() -> Option<Value> {
    (b'C'..=b'Z')
        .map(|c| format!("{}:\\", c as char))
        .find(|r| env::is_recovery_media(r))
        .and_then(|r| std::fs::read_to_string(std::path::Path::new(&r).join(env::MEDIA_MARKER)).ok())
        .and_then(|t| serde_json::from_str(t.trim_start_matches('\u{feff}')).ok())
}

/// The About page.
fn about(d: &DrawItem) {
    let t = theme();
    let info = build_info();
    paint_item(d, t.bg, |c, r| {
        card(c, &r, 0x7a3fd0);
        let pad = px(22);
        let head = Rect { left: pad, top: px(22), right: r.right - pad, bottom: px(96) };
        c.round(&head, px(12), Fill::Across(0x1f4fd1, 0x7a3fd0), None);
        c.text("💽", &Rect { left: head.left + px(16), right: head.left + px(60), ..head }, emoji(26), 0xffffff, LEFT);
        c.text(env::PRODUCT, &Rect { left: head.left + px(62), top: head.top + px(10), bottom: head.top + px(42), ..head }, font(22, true), 0xffffff, LEFT);
        let line = format!("Version {}  ·  {}", env::VERSION, env::edition());
        c.text(&line, &Rect { left: head.left + px(62), top: head.top + px(42), bottom: head.top + px(66), ..head }, font(13, false), 0xe6e6ff, LEFT);

        let mut y = px(112);
        let mut row = |c: &mut Canvas, name: &str, value: &str| {
            c.text(name, &Rect::new(pad, y, px(170), px(22)), font(13, true), t.muted, LEFT);
            let (_, h) = c.measure(value, font(13, false), r.right - pad - px(190) - pad, style::WRAP);
            c.text(value, &Rect::new(pad + px(180), y + px(2), r.right - pad * 2 - px(180), h.max(px(20))), font(13, false), t.ink, style::WRAP);
            y += h.max(px(20)) + px(8);
        };
        row(c, "Made by", "Shuaib Hunzai");
        row(c, "What it does", "Backs up, restores and clones whole disks, changes partitions, checks file systems and finds deleted files, from a recovery USB or DVD while Windows is not running. Nothing changes on any disk until you choose it and accept the warning.");
        if let Some(i) = &info {
            let s = |k: &str| i[k].as_str().unwrap_or("").to_string();
            let built = s("built").chars().take(16).collect::<String>().replace('T', " ");
            let commit = if i["git_uncommitted_changes"] == true { format!("{} (with changes not yet committed)", s("git_commit")) } else { s("git_commit") };
            row(c, "This media", &format!("built {built}, source {commit}, Windows PE {}", s("winpe_addon")));
        }
        row(c, "Logs and journals", &env::data_dir().map(|p| p.display().to_string()).unwrap_or_else(|e| e));
        row(c, "Status", "A prototype, tested in virtual machines, not yet on a physical computer. Keep backups of anything that matters.");
        row(c, "Windows PE", "Windows PE is Microsoft's, for deploying, troubleshooting and recovering Windows; it may not be used as an everyday operating system.");
        credit(c, &Rect { left: pad, top: r.bottom - px(38), right: r.right - pad, bottom: r.bottom - px(16) });
    });
}
