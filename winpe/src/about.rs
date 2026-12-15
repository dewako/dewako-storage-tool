//! The About window, as in Dewako PC Info: the animated Dewako IT Solutions logo in a card,
//! the product and its version, who made it and how to reach them, over the dimmed window.
//! The logo is drawn from the same SVG, by the same rules (the k's stem blinks like a
//! cursor and "SOLUTIONS" is typed letter by letter).
use super::style::{self, font, mix, theme, Canvas, Fill, Hwnd, Rect, CENTER, LEFT, WRAP};
use std::ffi::c_void;
use std::sync::atomic::{AtomicBool, AtomicIsize, Ordering::Relaxed};
use std::sync::Mutex;

const SVG: &str = include_str!("../assets/logo.svg");

const WHATSAPP: (&str, &str) = ("https://wa.me/923450844886", "+923450844886");
const WEBSITE: (&str, &str) = ("https://www.dewako.tech", "www.dewako.tech");

// ---------------------------------------------------------------- the logo

#[derive(Clone, Copy, Debug, PartialEq)]
struct Pt {
    x: f32,
    y: f32,
}

/// The first paths of the logo file are the word "Dewako"; the rest is "IT SOLUTIONS".
const CURSOR_PART: usize = 5;
const SOLUTIONS: usize = 10;
const LETTERS: usize = 9;
const LOOP_MS: u128 = 3500;

/// Which parts show `ms` after the window opened: the k's stem blinks every 0.53 s; the
/// letters of "SOLUTIONS" come after 0.61 s, one every 0.11 s, and stay until the loop ends.
fn shows(part: usize, ms: u128) -> bool {
    let t = (ms % LOOP_MS) as f32;
    let typed = if t < 611.1 { 0 } else { (((t - 611.1) / 111.1) as usize + 1).min(LETTERS) };
    match part {
        CURSOR_PART => ms % 1060 < 530,
        p if p >= SOLUTIONS => p - SOLUTIONS < typed,
        _ => true,
    }
}

/// The logo's outlines, one entry per `<path>`, with whether it has the accent colour.
/// Handles the commands the file uses: M L H V A Z, with translate and scale.
fn wordmark(svg: &str) -> Vec<(bool, Vec<Vec<Pt>>)> {
    let attr = |tag: &str, name: &str| Some(tag.split_once(&format!("{name}=\""))?.1.split_once('"')?.0.to_string());
    svg.split("<path")
        .skip(1)
        .filter_map(|tag| {
            let accent = attr(tag, "fill")? == "#4C099E";
            let transform = attr(tag, "transform")?;
            let shift: Vec<f32> = transform.strip_prefix("translate(")?.split(')').next()?.split(' ').filter_map(|v| v.parse().ok()).collect();
            let (dx, dy) = (shift[0], shift.get(1).copied().unwrap_or(0.0));
            let k: f32 = transform.split_once("scale(").and_then(|(_, v)| v.split(')').next()?.parse().ok()).unwrap_or(1.0);
            let d = attr(tag, " d")?;
            let mut out: Vec<Vec<Pt>> = vec![];
            let (mut at, mut rest) = (Pt { x: 0.0, y: 0.0 }, d.as_str());
            while let Some(cmd) = rest.chars().next() {
                let end = rest[1..].find(|c: char| c.is_ascii_alphabetic()).map_or(rest.len(), |i| i + 1);
                let n: Vec<f32> = rest[1..end].split([' ', ',']).filter_map(|x| x.parse().ok()).collect();
                rest = &rest[end..];
                let from = at;
                match (cmd, &n[..]) {
                    ('M', &[x, y]) => {
                        at = Pt { x: x * k + dx, y: y * k + dy };
                        out.push(vec![at]);
                    }
                    ('L', &[x, y]) => at = Pt { x: x * k + dx, y: y * k + dy },
                    ('H', &[x]) => at.x = x * k + dx,
                    ('V', &[y]) => at.y = y * k + dy,
                    ('A', &[rx, ry, turn, large, sweep, x, y]) => {
                        at = Pt { x: x * k + dx, y: y * k + dy };
                        if let Some(o) = out.last_mut() {
                            arc(o, from, at, rx * k, ry * k, turn.to_radians(), large != 0.0, sweep != 0.0);
                        }
                        continue;
                    }
                    _ => continue,
                }
                if cmd != 'M'
                    && let Some(o) = out.last_mut()
                {
                    o.push(at);
                }
            }
            Some((accent, out))
        })
        .collect()
}

/// The SVG specification's conversion from end points to centre and angles (appendix B.2.4),
/// as short straight lines.
#[allow(clippy::too_many_arguments)]
fn arc(out: &mut Vec<Pt>, from: Pt, to: Pt, rx: f32, ry: f32, turn: f32, large: bool, sweep: bool) {
    let (sin, cos) = turn.sin_cos();
    let (hx, hy) = ((from.x - to.x) / 2.0, (from.y - to.y) / 2.0);
    let (x1, y1) = (cos * hx + sin * hy, cos * hy - sin * hx);
    let grow = ((x1 / rx).powi(2) + (y1 / ry).powi(2)).sqrt().max(1.0);
    let (rx, ry) = (rx * grow, ry * grow);
    let d = (rx * y1).powi(2) + (ry * x1).powi(2);
    if !d.is_normal() {
        return out.push(to);
    }
    let k = (((rx * ry).powi(2) - d).max(0.0) / d).sqrt() * if large == sweep { -1.0 } else { 1.0 };
    let (cx, cy) = (k * rx * y1 / ry, -k * ry * x1 / rx);
    let (mx, my) = ((from.x + to.x) / 2.0 + cos * cx - sin * cy, (from.y + to.y) / 2.0 + sin * cx + cos * cy);
    let start = ((y1 - cy) / ry).atan2((x1 - cx) / rx);
    let mut angle = ((-y1 - cy) / ry).atan2((-x1 - cx) / rx) - start;
    let full = std::f32::consts::TAU;
    if sweep && angle < 0.0 {
        angle += full;
    } else if !sweep && angle > 0.0 {
        angle -= full;
    }
    let n = (angle.abs() / full * 64.0).ceil().max(1.0) as i32;
    for i in 1..n {
        let (s, c) = (start + angle * i as f32 / n as f32).sin_cos();
        out.push(Pt { x: mx + cos * rx * c - sin * ry * s, y: my + sin * rx * c + cos * ry * s });
    }
    out.push(to);
}

/// Fills closed outlines with smooth edges; an outline inside another one is a hole.
fn fill(c: &mut Canvas, outlines: &[Vec<Pt>], color: u32) {
    const ROWS: i32 = 8;
    let (mut top, mut bottom) = (f32::MAX, f32::MIN);
    for p in outlines.iter().flatten() {
        (top, bottom) = (top.min(p.y), bottom.max(p.y));
    }
    let width = c.w as usize;
    let mut cover = vec![0f32; width];
    let mut cross: Vec<f32> = vec![];
    for y in (top.floor() as i32).max(0)..(bottom.ceil() as i32).min(c.h) {
        let (mut lo, mut hi) = (width, 0);
        for sub in 0..ROWS {
            let sy = y as f32 + (sub as f32 + 0.5) / ROWS as f32;
            cross.clear();
            for o in outlines {
                for (i, a) in o.iter().enumerate() {
                    let b = &o[(i + 1) % o.len()];
                    if (a.y <= sy) != (b.y <= sy) {
                        cross.push(a.x + (sy - a.y) / (b.y - a.y) * (b.x - a.x));
                    }
                }
            }
            cross.sort_by(f32::total_cmp);
            for pair in cross.chunks_exact(2) {
                let x = |v: f32| v.clamp(0.0, width as f32);
                let (x0, x1) = (x(pair[0]), x(pair[1]));
                let (first, end) = (x0 as usize, x1.ceil() as usize);
                for (i, p) in cover.iter_mut().enumerate().take(end).skip(first) {
                    *p += (x1.min(i as f32 + 1.0) - x0.max(i as f32)).max(0.0) / ROWS as f32;
                }
                (lo, hi) = (lo.min(first), hi.max(end));
            }
        }
        for (i, v) in cover.iter_mut().enumerate().take(hi).skip(lo) {
            c.blend(i as i32, y, color, std::mem::take(v));
        }
    }
}

/// Draws the whole logo `height` pixels tall for its letters (the file's letters are 100 high).
fn logo(c: &mut Canvas, x: f32, y: f32, height: f32, ink: u32, accent: u32, ms: u128) {
    static PARTS: Mutex<Vec<(bool, Vec<Vec<Pt>>)>> = Mutex::new(Vec::new());
    let mut parts = PARTS.lock().unwrap_or_else(|p| p.into_inner());
    if parts.is_empty() {
        *parts = wordmark(SVG);
    }
    let k = height / 100.0;
    for (i, (is_accent, outlines)) in parts.iter().enumerate() {
        if shows(i, ms) {
            let placed: Vec<Vec<Pt>> = outlines.iter().map(|o| o.iter().map(|p| Pt { x: x + p.x * k, y: y + p.y * k }).collect()).collect();
            fill(c, &placed, if *is_accent { accent } else { ink });
        }
    }
}

// ---------------------------------------------------------------- the window

#[repr(C)]
struct WndClass {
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
    fn RegisterClassExW(c: *const WndClass) -> u16;
    fn CreateWindowExW(ex: u32, class: *const u16, title: *const u16, style: u32, x: i32, y: i32, w: i32, h: i32, parent: Hwnd, menu: isize, inst: isize, param: *const c_void) -> Hwnd;
    fn DestroyWindow(h: Hwnd) -> i32;
    fn DefWindowProcW(h: Hwnd, m: u32, w: usize, l: isize) -> isize;
    fn GetMessageW(m: *mut Msg, h: Hwnd, a: u32, b: u32) -> i32;
    fn TranslateMessage(m: *const Msg) -> i32;
    fn DispatchMessageW(m: *const Msg) -> isize;
    fn PostQuitMessage(code: i32);
    fn LoadCursorW(inst: isize, name: usize) -> isize;
    fn SetForegroundWindow(h: Hwnd) -> i32;
    fn SetFocus(h: Hwnd) -> Hwnd;
    fn EnableWindow(h: Hwnd, on: i32) -> i32;
    fn ShowWindow(h: Hwnd, cmd: i32) -> i32;
    fn SetTimer(h: Hwnd, id: usize, ms: u32, f: *const c_void) -> usize;
    fn KillTimer(h: Hwnd, id: usize) -> i32;
    fn InvalidateRect(h: Hwnd, r: *const Rect, erase: i32) -> i32;
    fn GetClientRect(h: Hwnd, r: *mut Rect) -> i32;
    fn ClientToScreen(h: Hwnd, p: *mut [i32; 2]) -> i32;
    fn GetDC(h: Hwnd) -> isize;
    fn ReleaseDC(h: Hwnd, dc: isize) -> i32;
    fn RedrawWindow(h: Hwnd, r: *const Rect, region: isize, flags: u32) -> i32;
    fn SetCursor(c: isize) -> isize;
    fn OpenClipboard(h: Hwnd) -> i32;
    fn EmptyClipboard() -> i32;
    fn SetClipboardData(f: u32, h: isize) -> isize;
    fn CloseClipboard() -> i32;
}
#[link(name = "gdi32")]
unsafe extern "system" {
    fn BitBlt(to: isize, x: i32, y: i32, w: i32, h: i32, from: isize, fx: i32, fy: i32, op: u32) -> i32;
}
#[link(name = "kernel32")]
unsafe extern "system" {
    fn GetModuleHandleW(name: *const u16) -> isize;
    fn GlobalAlloc(flags: u32, bytes: usize) -> isize;
    fn GlobalLock(h: isize) -> *mut c_void;
    fn GlobalUnlock(h: isize) -> i32;
}
#[link(name = "shell32")]
unsafe extern "system" {
    fn ShellExecuteW(h: Hwnd, verb: *const u16, file: *const u16, args: *const u16, dir: *const u16, show: i32) -> isize;
}

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(Some(0)).collect()
}

struct State {
    product: String,
    version: String,
    back: Vec<u32>,
    since: std::time::Instant,
    mouse: (i32, i32),
    /// What clicking a place does: open a link, or close.
    hits: Vec<(Rect, Hit)>,
    note: String,
    done: bool,
}
#[derive(Clone, Copy, PartialEq)]
enum Hit {
    Link(&'static str, &'static str),
    Close,
    Panel,
}
static STATE: Mutex<Option<State>> = Mutex::new(None);
static OPEN: AtomicIsize = AtomicIsize::new(0);

fn with<R>(f: impl FnOnce(&mut State) -> R) -> Option<R> {
    STATE.lock().unwrap_or_else(|p| p.into_inner()).as_mut().map(f)
}

fn has(r: &Rect, p: (i32, i32)) -> bool {
    p.0 >= r.left && p.0 < r.right && p.1 >= r.top && p.1 < r.bottom
}

/// The logo's purple: the file's own, and its tint on dark grounds.
fn purple() -> u32 {
    if style::is_dark() { 0xB88BF8 } else { 0x4C099E }
}

fn draw(c: &mut Canvas, s: &mut State) {
    let t = theme();
    let px = style::px;
    if c.pixels_len() == s.back.len() {
        c.set_pixels(&s.back);
    }
    let (pw, ph) = (px(460), px(424));
    let b = Rect::new((c.w - pw) / 2, (c.h - ph) / 2, pw, ph);
    s.hits = vec![(b, Hit::Panel)];
    c.round(&b, px(10), Fill::Solid(t.card), Some((1, t.line)));
    // The logo card, as in Dewako PC Info: the card follows the artwork's height.
    let size = px(290) as f32;
    let card = Rect::new(b.left + px(20), b.top + px(20), pw - px(40), (size * 155.0 / 525.5) as i32 + px(52));
    c.round(&card, px(10), Fill::Solid(t.bg), None);
    logo(c, b.left as f32 + (pw as f32 - size) / 2.0, (card.top + px(26)) as f32, size / 5.255, t.ink, purple(), s.since.elapsed().as_millis());
    let line = |y: i32, h: i32| Rect::new(b.left + px(32), y, pw - px(64), h);
    let mut y = card.bottom + px(14);
    c.text(&s.product, &line(y, px(34)), font(24, true), t.ink, CENTER);
    c.text(&format!("Version {}", s.version), &line(y + px(32), px(20)), font(12, false), t.muted, CENTER);
    y += px(66);
    let rows: [(&str, &str, Option<(&'static str, &'static str)>); 4] = [
        ("Made by", "Dewako IT Solutions", None),
        ("Address", "Amir Hayat Market opposite Pakistan Post AliAbad Hunza", None),
        ("WhatsApp", WHATSAPP.1, Some(WHATSAPP)),
        ("Website", WEBSITE.1, Some(WEBSITE)),
    ];
    for (name, value, link) in rows {
        let tall = if name == "Address" { px(44) } else { px(22) };
        c.text(name, &Rect::new(b.left + px(32), y, px(100), px(22)), font(14, false), t.muted, LEFT);
        let mut x = b.left + px(138);
        if let Some(link) = link {
            let tw = c.measure(value, font(14, false), 4000, LEFT).0;
            let icon = if name == "WhatsApp" { px(28) } else { 0 };
            let r = Rect::new(x - px(6), y - px(2), tw + icon + px(12), px(26));
            if has(&r, s.mouse) {
                c.round(&r, px(6), Fill::Solid(mix(t.ink, t.card, 0.07)), None);
            }
            s.hits.push((r, Hit::Link(link.0, link.1)));
            if name == "WhatsApp" {
                // WhatsApp's green disc with a white handset.
                let d = Rect::new(x, y + px(1), px(20), px(20));
                c.round(&d, px(10), Fill::Solid(0x25D366), None);
                c.text("\u{E717}", &d, style::symbol(11), 0xffffff, CENTER);
                x += icon;
            }
            c.text(value, &Rect::new(x, y, tw + px(4), px(22)), font(14, false), purple(), LEFT);
        } else {
            c.text(value, &Rect::new(x, y + px(1), pw - px(170), tall), font(14, false), t.ink, WRAP);
        }
        y += tall + px(1);
    }
    let foot = if s.note.is_empty() { "© 2026 Dewako IT Solutions".to_string() } else { s.note.clone() };
    c.text(&foot, &Rect::new(b.left + px(32), b.bottom - px(48), px(260), px(32)), font(12, false), t.muted, LEFT);
    let close = Rect::new(b.right - px(32) - px(88), b.bottom - px(48), px(88), px(32));
    s.hits.push((close, Hit::Close));
    let hot = has(&close, s.mouse);
    c.round(&close, px(6), Fill::Solid(if hot { mix(t.ink, t.card, 0.07) } else { t.card }), Some((1, t.line)));
    c.text("Close", &close, font(14, false), t.ink, CENTER);
}

/// Opens a link with the program Windows has for it; where there is none, as in WinPE,
/// copies its text instead.
fn open_link(h: Hwnd, url: &str, text: &str) -> String {
    let (verb, file) = (wide("open"), wide(url));
    // SAFETY: NUL-terminated strings.
    if unsafe { ShellExecuteW(h, verb.as_ptr(), file.as_ptr(), std::ptr::null(), std::ptr::null(), 1) } > 32 {
        return String::new();
    }
    let data: Vec<u16> = wide(text);
    // SAFETY: CF_UNICODETEXT in movable memory that the clipboard owns once set.
    let ok = unsafe {
        let mut ok = false;
        if OpenClipboard(h) != 0 {
            EmptyClipboard();
            let mem = GlobalAlloc(2, data.len() * 2);
            let p = GlobalLock(mem);
            if !p.is_null() {
                std::ptr::copy_nonoverlapping(data.as_ptr(), p.cast(), data.len());
                GlobalUnlock(mem);
                ok = SetClipboardData(13, mem) != 0;
            }
            CloseClipboard();
        }
        ok
    };
    if ok { format!("Copied: {text}") } else { "Could not copy: the clipboard is in use.".into() }
}

unsafe extern "system" fn proc_(h: Hwnd, msg: u32, wp: usize, lp: isize) -> isize {
    let at = || ((lp & 0xFFFF) as i16 as i32, (lp >> 16 & 0xFFFF) as i16 as i32);
    match msg {
        0x0F => style::paint(h, theme().bg, |c| {
            with(|s| draw(c, s));
        }),
        0x14 => return 1,
        0x113 => {
            // SAFETY: our own window, all of it.
            unsafe { InvalidateRect(h, std::ptr::null(), 0) };
        }
        0x200 => {
            let p = at();
            let link = with(|s| {
                s.mouse = p;
                s.hits.iter().skip(1).any(|(r, k)| has(r, p) && *k != Hit::Panel)
            });
            // SAFETY: a system cursor: the hand over links, the arrow elsewhere.
            unsafe { SetCursor(LoadCursorW(0, if link == Some(true) { 32649 } else { 32512 })) };
        }
        0x202 => {
            let p = at();
            // The last place hit wins: links and Close lie on the panel. Outside it, close.
            let hit = with(|s| s.hits.iter().rev().find(|(r, _)| has(r, p)).map(|x| x.1)).flatten();
            match hit {
                Some(Hit::Link(url, text)) => {
                    let note = open_link(h, url, text);
                    with(|s| s.note = note);
                }
                Some(Hit::Panel) => {}
                _ => {
                    with(|s| s.done = true);
                }
            }
        }
        // Esc, Enter or Space close it.
        0x100 if matches!(wp, 0x1B | 0x0D | 0x20) => {
            with(|s| s.done = true);
        }
        0x20 => return 1, // WM_SETCURSOR: set on mouse moves
        // SAFETY: default handling for everything else.
        _ => return unsafe { DefWindowProcW(h, msg, wp, lp) },
    }
    0
}

/// Shows About over `owner` until it is closed.
pub fn show(owner: Hwnd, product: &str, version: &str) {
    if OPEN.load(Relaxed) != 0 {
        return;
    }
    let t = theme();
    let mut r = Rect::default();
    let mut at = [0i32; 2];
    // SAFETY: our own window; out parameters on the stack; reads the window off the screen.
    let back = unsafe {
        GetClientRect(owner, &mut r);
        ClientToScreen(owner, &mut at);
        RedrawWindow(owner, std::ptr::null(), 0, 0x180);
        let mut c = Canvas::new(r.width(), r.height(), t.bg);
        let screen = GetDC(0);
        BitBlt(c.dc, 0, 0, c.w, c.h, screen, at[0], at[1], 0x00CC_0020);
        ReleaseDC(0, screen);
        c.dimmed(0.5)
    };
    *STATE.lock().unwrap_or_else(|p| p.into_inner()) =
        Some(State { product: product.into(), version: version.into(), back, since: std::time::Instant::now(), mouse: (-1, -1), hits: vec![], note: String::new(), done: false });
    static CLASS: AtomicBool = AtomicBool::new(false);
    let class = wide("DewakoAbout");
    // SAFETY: Win32 window creation with valid, NUL-terminated strings; a modal loop on
    // this thread, as MessageBox runs one.
    unsafe {
        let inst = GetModuleHandleW(std::ptr::null());
        if !CLASS.swap(true, Relaxed) {
            let wc = WndClass { size: std::mem::size_of::<WndClass>() as u32, style: 0, proc_, cls_extra: 0, wnd_extra: 0, instance: inst, icon: 0, cursor: LoadCursorW(0, 32512), background: 0, menu: std::ptr::null(), class_name: class.as_ptr(), icon_sm: 0 };
            RegisterClassExW(&wc);
        }
        let h = CreateWindowExW(0, class.as_ptr(), wide("About").as_ptr(), 0x8000_0000, at[0], at[1], r.width(), r.height(), owner, 0, inst, std::ptr::null());
        if h == 0 {
            return;
        }
        OPEN.store(h, Relaxed);
        EnableWindow(owner, 0);
        ShowWindow(h, 5);
        SetForegroundWindow(h);
        SetFocus(h);
        SetTimer(h, 1, 50, std::ptr::null());
        let mut m = Msg { hwnd: 0, message: 0, wparam: 0, lparam: 0, time: 0, pt: [0, 0], private: 0 };
        while !with(|s| s.done).unwrap_or(true) {
            match GetMessageW(&mut m, 0, 0, 0) {
                ..=0 => {
                    PostQuitMessage(0);
                    break;
                }
                _ => {
                    TranslateMessage(&m);
                    DispatchMessageW(&m);
                }
            }
        }
        KillTimer(h, 1);
        EnableWindow(owner, 1);
        OPEN.store(0, Relaxed);
        DestroyWindow(h);
        SetForegroundWindow(owner);
        *STATE.lock().unwrap_or_else(|p| p.into_inner()) = None;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_logo_file_reads_as_the_wordmark_and_its_tagline() {
        let parts = wordmark(SVG);
        assert!(parts.len() > SOLUTIONS + LETTERS - 1, "{} parts", parts.len());
        assert!(parts.iter().take(8).any(|p| p.0), "the accent of the k");
        assert!(parts.iter().all(|p| !p.1.is_empty() && p.1.iter().all(|o| o.len() >= 3)));
        // Everything lies inside the file's 605.5 x 235 picture.
        assert!(parts.iter().flat_map(|p| p.1.iter().flatten()).all(|p| (0.0..=606.0).contains(&p.x) && (0.0..=235.0).contains(&p.y)));
    }

    #[test]
    fn the_animation_types_solutions_and_blinks_the_stem() {
        assert!(!shows(SOLUTIONS, 100) && shows(SOLUTIONS, 700) && !shows(SOLUTIONS + 8, 700));
        assert!(shows(SOLUTIONS + 8, 3000));
        assert!(shows(CURSOR_PART, 100) && !shows(CURSOR_PART, 600));
        assert!(shows(0, 600), "the D always shows");
    }

    #[test]
    fn the_logo_fills_its_letters() {
        style::fit((1008, 712), (1008, 712), 188);
        let mut c = Canvas::new(300, 120, 0xffffff);
        logo(&mut c, 10.0, 10.0, 40.0, 0x000000, 0x4C099E, 3000);
        let inked = c.count(|p| p & 0xffffff != 0xffffff);
        assert!(inked > 1500 && inked < 300 * 120 / 2, "{inked} pixels");
    }
}
