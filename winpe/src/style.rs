//! The desktop app's look for the native WinPE windows: its colours (App.css), rounded
//! cards and buttons, accent per drive, light and dark themes, and warning popups over a
//! dimmed window. WinPE has no web engine and no guarantee of GDI+ or Direct2D, so
//! shapes are drawn into a bitmap here, with smooth edges, and only text uses GDI.
use std::ffi::c_void;
use std::sync::atomic::{AtomicBool, AtomicI32, AtomicIsize, Ordering::Relaxed};
use std::sync::Mutex;

pub type Hwnd = isize;

#[repr(C)]
#[derive(Clone, Copy, Default, Debug, PartialEq)]
pub struct Rect {
    pub left: i32,
    pub top: i32,
    pub right: i32,
    pub bottom: i32,
}
impl Rect {
    pub const fn new(x: i32, y: i32, w: i32, h: i32) -> Rect {
        Rect { left: x, top: y, right: x + w, bottom: y + h }
    }
    pub fn width(&self) -> i32 {
        self.right - self.left
    }
    pub fn height(&self) -> i32 {
        self.bottom - self.top
    }
    pub fn inset(&self, x: i32, y: i32) -> Rect {
        Rect { left: self.left + x, top: self.top + y, right: self.right - x, bottom: self.bottom - y }
    }
}

/// DRAWITEMSTRUCT
#[repr(C)]
pub struct DrawItem {
    pub kind: u32,
    pub id: u32,
    pub item: u32,
    pub action: u32,
    pub state: u32,
    pub hwnd: Hwnd,
    pub dc: isize,
    pub rect: Rect,
    pub data: usize,
}

#[repr(C)]
struct PaintStruct {
    dc: isize,
    erase: i32,
    rect: Rect,
    restore: i32,
    update: i32,
    reserved: [u8; 32],
}
#[repr(C)]
struct BitmapInfo {
    size: u32,
    width: i32,
    height: i32,
    planes: u16,
    bits: u16,
    compression: u32,
    image: u32,
    xppm: i32,
    yppm: i32,
    used: u32,
    important: u32,
    colors: [u32; 1],
}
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
#[repr(C)]
struct TrackMouse {
    size: u32,
    flags: u32,
    hwnd: Hwnd,
    hover: u32,
}

#[link(name = "user32")]
unsafe extern "system" {
    fn BeginPaint(h: Hwnd, p: *mut PaintStruct) -> isize;
    fn EndPaint(h: Hwnd, p: *const PaintStruct) -> i32;
    fn GetClientRect(h: Hwnd, r: *mut Rect) -> i32;
    fn ClientToScreen(h: Hwnd, p: *mut [i32; 2]) -> i32;
    fn InvalidateRect(h: Hwnd, r: *const Rect, erase: i32) -> i32;
    fn DrawTextW(dc: isize, t: *const u16, n: i32, r: *mut Rect, format: u32) -> i32;
    fn SendMessageW(h: Hwnd, m: u32, w: usize, l: isize) -> isize;
    fn SetWindowLongPtrW(h: Hwnd, index: i32, value: isize) -> isize;
    fn CallWindowProcW(f: isize, h: Hwnd, m: u32, w: usize, l: isize) -> isize;
    fn GetDC(h: Hwnd) -> isize;
    fn ReleaseDC(h: Hwnd, dc: isize) -> i32;
    fn GetFocus() -> Hwnd;
    fn SetFocus(h: Hwnd) -> Hwnd;
    fn IsWindowEnabled(h: Hwnd) -> i32;
    fn EnableWindow(h: Hwnd, on: i32) -> i32;
    fn TrackMouseEvent(t: *mut TrackMouse) -> i32;
    fn RegisterClassExW(c: *const WndClass) -> u16;
    fn CreateWindowExW(ex: u32, class: *const u16, title: *const u16, style: u32, x: i32, y: i32, w: i32, h: i32, parent: Hwnd, menu: isize, inst: isize, param: *const c_void) -> Hwnd;
    fn DestroyWindow(h: Hwnd) -> i32;
    fn DefWindowProcW(h: Hwnd, m: u32, w: usize, l: isize) -> isize;
    fn GetMessageW(m: *mut Msg, h: Hwnd, a: u32, b: u32) -> i32;
    fn TranslateMessage(m: *const Msg) -> i32;
    fn DispatchMessageW(m: *const Msg) -> isize;
    fn IsDialogMessageW(h: Hwnd, m: *const Msg) -> i32;
    fn PostQuitMessage(code: i32);
    fn LoadCursorW(inst: isize, name: usize) -> isize;
    fn SetForegroundWindow(h: Hwnd) -> i32;
    fn GetWindowTextW(h: Hwnd, t: *mut u16, n: i32) -> i32;
    fn RedrawWindow(h: Hwnd, r: *const Rect, region: isize, flags: u32) -> i32;
}
#[link(name = "gdi32")]
unsafe extern "system" {
    fn CreateCompatibleDC(dc: isize) -> isize;
    fn DeleteDC(dc: isize) -> i32;
    fn CreateDIBSection(dc: isize, info: *const BitmapInfo, usage: u32, bits: *mut *mut u32, section: isize, offset: u32) -> isize;
    fn SelectObject(dc: isize, o: isize) -> isize;
    fn DeleteObject(o: isize) -> i32;
    fn BitBlt(to: isize, x: i32, y: i32, w: i32, h: i32, from: isize, fx: i32, fy: i32, op: u32) -> i32;
    fn GdiFlush() -> i32;
    fn GetDeviceCaps(dc: isize, i: i32) -> i32;
    fn SetBkMode(dc: isize, mode: i32) -> i32;
    fn SetBkColor(dc: isize, color: u32) -> u32;
    fn SetTextColor(dc: isize, color: u32) -> u32;
    fn CreateSolidBrush(color: u32) -> isize;
    fn CreateFontW(h: i32, w: i32, esc: i32, ori: i32, weight: i32, italic: u32, underline: u32, strike: u32, charset: u32, out: u32, clip: u32, quality: u32, pitch: u32, face: *const u16) -> isize;
}
#[link(name = "kernel32")]
unsafe extern "system" {
    fn GetModuleHandleW(name: *const u16) -> isize;
    fn LoadLibraryW(name: *const u16) -> isize;
    fn GetProcAddress(m: isize, name: *const u8) -> *const c_void;
}

#[allow(dead_code)]
mod logo_data {
    include!("logo_data.rs");
}

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(Some(0)).collect()
}

// ---------------------------------------------------------------- colours

/// Colours are 0xRRGGBB, as in App.css.
#[derive(Clone, Copy)]
pub struct Theme {
    pub bg: u32,
    pub card: u32,
    pub ink: u32,
    pub muted: u32,
    pub line: u32,
    pub series: u32,
    pub good: u32,
    pub warn: u32,
    pub crit: u32,
}
const LIGHT: Theme = Theme { bg: 0xf1f1ee, card: 0xfcfcfb, ink: 0x0b0b0b, muted: 0x5f5e58, line: 0xe1e0d9, series: 0x2a78d6, good: 0x0ca30c, warn: 0xfab219, crit: 0xd03b3b };
const DARK: Theme = Theme { bg: 0x0d0d0d, card: 0x1a1a19, ink: 0xffffff, muted: 0xa3a29c, line: 0x32322f, series: 0x3987e5, good: 0x0ca30c, warn: 0xfab219, crit: 0xd03b3b };

static IS_DARK: AtomicBool = AtomicBool::new(false);

pub fn theme() -> Theme {
    if IS_DARK.load(Relaxed) { DARK } else { LIGHT }
}
pub fn is_dark() -> bool {
    IS_DARK.load(Relaxed)
}
pub fn set_dark(on: bool) {
    IS_DARK.store(on, Relaxed);
    for h in SCROLLS.lock().unwrap_or_else(|p| p.into_inner()).iter() {
        scroll_theme(*h);
    }
}

static SCROLLS: Mutex<Vec<Hwnd>> = Mutex::new(Vec::new());

/// Lets a control's scroll bars follow the light or dark theme.
pub fn scrolls(h: Hwnd) {
    scroll_theme(h);
    SCROLLS.lock().unwrap_or_else(|p| p.into_inner()).push(h);
}

/// Windows' own dark scroll bars, where it has them; otherwise they stay as they are.
fn scroll_theme(h: Hwnd) {
    let name = wide(if is_dark() { "DarkMode_Explorer" } else { "Explorer" });
    // SAFETY: SetWindowTheme, found at run time, with its documented signature.
    unsafe {
        let m = LoadLibraryW(wide("uxtheme.dll").as_ptr());
        let f = if m == 0 { std::ptr::null() } else { GetProcAddress(m, c"SetWindowTheme".as_ptr().cast()) };
        if !f.is_null() {
            std::mem::transmute::<*const c_void, unsafe extern "system" fn(Hwnd, *const u16, *const u16) -> i32>(f)(h, name.as_ptr(), std::ptr::null());
        }
    }
}

/// The accent of drive `n`, as in the app's sidebar.
pub fn drive_accent(n: u64) -> u32 {
    [0x2f7fe0, 0x9a5ce0, 0x0e97a8, 0xd0498f, 0x7d86a8][(n % 5) as usize]
}

/// `t` of `a` over `b`.
pub fn mix(a: u32, b: u32, t: f32) -> u32 {
    let c = |s: u32| ((a >> s & 255) as f32 * t + (b >> s & 255) as f32 * (1.0 - t)).round() as u32;
    c(16) << 16 | c(8) << 8 | c(0)
}
fn colorref(c: u32) -> u32 {
    (c & 255) << 16 | c & 0xff00 | c >> 16 & 255
}

// ---------------------------------------------------------------- scale

/// Works in real pixels on every display, so nothing is blurred or misplaced by Windows'
/// scaling, and returns the size a window starts with. Call before making any window.
pub fn start() -> (i32, i32) {
    #[link(name = "user32")]
    unsafe extern "system" {
        fn SetProcessDPIAware() -> i32;
        fn GetSystemMetrics(i: i32) -> i32;
    }
    // SAFETY: no pointers; the screen's size and dots per inch.
    let (w, h, dpi) = unsafe {
        SetProcessDPIAware();
        let dc = GetDC(0);
        let dpi = GetDeviceCaps(dc, 88);
        ReleaseDC(0, dc);
        (GetSystemMetrics(0), GetSystemMetrics(1), dpi.max(96))
    };
    ((1024 * dpi / 96).min(w), (752 * dpi / 96).min(h - 40 * dpi / 96))
}

/// The layout is written for a small screen and scaled to the one there is.
static SCALE: AtomicI32 = AtomicI32::new(1_000_000);
static STRETCH: AtomicI32 = AtomicI32::new(1_000_000);
static SIDE: AtomicI32 = AtomicI32::new(0);

/// Fits a layout of `base` size to a client area. `side` is the width of the sidebar,
/// which keeps its proportions while the rest also stretches sideways.
pub fn fit(client: (i32, i32), base: (i32, i32), side: i32) {
    let s = (client.0 as f64 / f64::from(base.0)).min(client.1 as f64 / f64::from(base.1)).clamp(0.75, 4.0);
    let stretch = ((f64::from(client.0) - f64::from(side) * s) / (f64::from(base.0 - side) * s)).max(1.0);
    SCALE.store((s * 1e6).round() as i32, Relaxed);
    STRETCH.store((stretch * 1e6).round() as i32, Relaxed);
    SIDE.store(side, Relaxed);
}
pub fn px(v: i32) -> i32 {
    (f64::from(v) * f64::from(SCALE.load(Relaxed)) / 1e6).round() as i32
}
/// A layout rectangle in screen pixels.
pub fn place(r: Rect) -> Rect {
    let side = SIDE.load(Relaxed);
    let x = |v: i32| {
        if v <= side {
            px(v)
        } else {
            px(side) + (f64::from(v - side) * f64::from(SCALE.load(Relaxed)) * f64::from(STRETCH.load(Relaxed)) / 1e12).round() as i32
        }
    };
    Rect { left: x(r.left), top: px(r.top), right: x(r.right), bottom: px(r.bottom) }
}

// ---------------------------------------------------------------- fonts

static FONTS: Mutex<Vec<((i32, i32, bool), isize)>> = Mutex::new(Vec::new());

/// A font of `size` layout pixels. WinPE has Segoe UI's bold but not its regular weight.
pub fn font(size: i32, bold: bool) -> isize {
    make_font(size, if bold { 700 } else { 400 }, false)
}
pub fn emoji(size: i32) -> isize {
    make_font(size, 400, true)
}
/// Windows' own symbol font (Segoe MDL2 Assets), which WinPE has too.
pub fn symbol(size: i32) -> isize {
    make_font(size, 401, true)
}
fn make_font(size: i32, weight: i32, emoji: bool) -> isize {
    let key = (px(size), weight, emoji);
    let mut fonts = FONTS.lock().unwrap_or_else(|p| p.into_inner());
    if let Some(f) = fonts.iter().find(|f| f.0 == key) {
        return f.1;
    }
    let face = wide(if emoji && weight == 401 { "Segoe MDL2 Assets" } else if emoji { "Segoe UI Emoji" } else if weight >= 600 { "Segoe UI" } else { app_lib::environment::ui_font() });
    // SAFETY: a NUL-terminated face name; fonts live as long as the program.
    let f = unsafe { CreateFontW(-key.0, 0, 0, 0, weight, 0, 0, 0, 1, 0, 0, 5, 0, face.as_ptr()) };
    fonts.push((key, f));
    f
}

// ---------------------------------------------------------------- canvas

pub const LEFT: u32 = 0x800 | 0x20 | 0x4 | 0x8000; // NOPREFIX, SINGLELINE, VCENTER, END_ELLIPSIS
pub const CENTER: u32 = LEFT | 0x1;
pub const WRAP: u32 = 0x800 | 0x10; // NOPREFIX, WORDBREAK

#[derive(Clone, Copy)]
pub enum Fill {
    Solid(u32),
    /// From the left colour to the right one.
    Across(u32, u32),
    /// Diagonal stripes of the second colour, for unallocated space.
    Hatch(u32, u32),
}

/// A bitmap to draw on, copied to the screen in one go, so nothing flickers.
pub struct Canvas {
    pub dc: isize,
    bitmap: isize,
    old: isize,
    bits: *mut u32,
    pub w: i32,
    pub h: i32,
}

impl Canvas {
    pub fn new(w: i32, h: i32, color: u32) -> Canvas {
        let (w, h) = (w.max(1), h.max(1));
        let info = BitmapInfo { size: 40, width: w, height: -h, planes: 1, bits: 32, compression: 0, image: 0, xppm: 0, yppm: 0, used: 0, important: 0, colors: [0] };
        let mut bits = std::ptr::null_mut();
        // SAFETY: a 32-bit top-down bitmap of w x h, owned by this canvas.
        let (dc, bitmap, old) = unsafe {
            let dc = CreateCompatibleDC(0);
            let bitmap = CreateDIBSection(dc, &info, 0, &mut bits, 0, 0);
            (dc, bitmap, SelectObject(dc, bitmap))
        };
        let mut c = Canvas { dc, bitmap, old, bits, w, h };
        c.pixels().fill(color);
        c
    }

    fn pixels(&mut self) -> &mut [u32] {
        if self.bits.is_null() {
            return &mut [];
        }
        // SAFETY: the bitmap has w * h pixels of 4 bytes; GDI is done with them after the flush.
        unsafe {
            GdiFlush();
            std::slice::from_raw_parts_mut(self.bits, (self.w * self.h) as usize)
        }
    }

    pub fn pixels_len(&mut self) -> usize {
        self.pixels().len()
    }
    pub fn set_pixels(&mut self, from: &[u32]) {
        self.pixels().copy_from_slice(from);
    }
    /// The picture, darkened by `amount` (0..1), for the ground of a popup.
    pub fn dimmed(&mut self, amount: f32) -> Vec<u32> {
        self.pixels().iter().map(|&p| mix(0, p & 0xffffff, amount)).collect()
    }
    /// How many pixels `test` holds for.
    pub fn count(&mut self, test: impl Fn(u32) -> bool) -> usize {
        self.pixels().iter().filter(|&&p| test(p)).count()
    }
    /// Mixes `color` over one pixel, `cover` (0..1) of it.
    pub fn blend(&mut self, x: i32, y: i32, color: u32, cover: f32) {
        let (w, h) = (self.w, self.h);
        if x < 0 || y < 0 || x >= w || y >= h || cover <= 0.0 {
            return;
        }
        let p = &mut self.pixels()[(y * w + x) as usize];
        *p = if cover >= 1.0 { color } else { mix(color, *p & 0xffffff, cover) };
    }

    /// Runs `color` for every pixel of `r` with how much of it (0..1) the shape covers.
    fn shape(&mut self, r: &Rect, cover: impl Fn(f32, f32) -> f32, color: impl Fn(i32, i32) -> u32) {
        let (w, h) = (self.w, self.h);
        let px = self.pixels();
        if px.is_empty() {
            return;
        }
        for y in r.top.max(0)..r.bottom.min(h) {
            for x in r.left.max(0)..r.right.min(w) {
                let a = cover(x as f32 + 0.5, y as f32 + 0.5).clamp(0.0, 1.0);
                if a > 0.0 {
                    let p = &mut px[(y * w + x) as usize];
                    *p = if a >= 1.0 { color(x, y) } else { mix(color(x, y), *p & 0xffffff, a) };
                }
            }
        }
    }

    /// A rounded rectangle with an optional border inside it.
    pub fn round(&mut self, r: &Rect, radius: i32, fill: Fill, border: Option<(i32, u32)>) {
        if r.width() <= 0 || r.height() <= 0 {
            return;
        }
        let (cx, cy) = ((r.left + r.right) as f32 / 2.0, (r.top + r.bottom) as f32 / 2.0);
        let (hw, hh) = (r.width() as f32 / 2.0, r.height() as f32 / 2.0);
        let rad = (radius as f32).min(hw).min(hh);
        // Signed distance from the edge, negative inside.
        let dist = move |x: f32, y: f32| {
            let (qx, qy) = ((x - cx).abs() - hw + rad, (y - cy).abs() - hh + rad);
            qx.max(0.0).hypot(qy.max(0.0)) + qx.max(qy).min(0.0) - rad
        };
        let (left, wide) = (r.left, r.width().max(1) as f32);
        let paint = move |x: i32, y: i32| match fill {
            Fill::Solid(c) => c,
            Fill::Across(a, b) => mix(b, a, (x - left) as f32 / wide),
            Fill::Hatch(a, b) => if (x + y).rem_euclid(px(12)) < px(6) { a } else { b },
        };
        if let Some((width, color)) = border {
            self.shape(r, |x, y| 0.5 - dist(x, y), |_, _| color);
            let t = width as f32;
            self.shape(r, |x, y| 0.5 - dist(x, y) - t, paint);
        } else {
            self.shape(r, |x, y| 0.5 - dist(x, y), paint);
        }
    }

    /// Fills closed outlines (even-odd, so holes work) with `color`, anti-aliased: each
    /// pixel row is sampled 4 times and every span adds the share of a pixel it covers.
    fn fill_outlines(&mut self, outlines: &[&[(f32, f32)]], origin: (f32, f32), scale: f32, color: u32) {
        const SUB: usize = 4;
        let (w, h) = (self.w, self.h);
        let mut cover = vec![0f32; (w * h) as usize];
        let pts = |p: &(f32, f32)| (origin.0 + p.0 * scale, origin.1 + p.1 * scale);
        let (mut top, mut bottom) = (f32::MAX, f32::MIN);
        for o in outlines {
            for p in o.iter() {
                let (_, y) = pts(p);
                top = top.min(y);
                bottom = bottom.max(y);
            }
        }
        let (first, last) = ((top.floor() as i32).max(0), (bottom.ceil() as i32).min(h - 1));
        for row in first..=last {
            for sub in 0..SUB {
                let y = row as f32 + (sub as f32 + 0.5) / SUB as f32;
                let mut xs: Vec<f32> = Vec::new();
                for o in outlines {
                    for i in 0..o.len() {
                        let (a, b) = (pts(&o[i]), pts(&o[(i + 1) % o.len()]));
                        if (a.1 <= y) != (b.1 <= y) {
                            xs.push(a.0 + (y - a.1) / (b.1 - a.1) * (b.0 - a.0));
                        }
                    }
                }
                xs.sort_by(|a, b| a.total_cmp(b));
                for pair in xs.chunks_exact(2) {
                    let (from, to) = (pair[0].max(0.0), pair[1].min(w as f32));
                    let mut x = from.floor() as i32;
                    while (x as f32) < to {
                        let share = (to.min(x as f32 + 1.0) - from.max(x as f32)).max(0.0);
                        cover[(row * w + x) as usize] += share / SUB as f32;
                        x += 1;
                    }
                }
            }
        }
        for row in first..=last {
            for x in 0..w {
                let a = cover[(row * w + x) as usize];
                if a > 0.0 {
                    self.blend(x, row, color, a.min(1.0));
                }
            }
        }
    }

    /// The Dewako wordmark with its top-left corner at (x, y), `width` pixels wide.
    pub fn logo(&mut self, x: i32, y: i32, width: i32, letters: u32, chevron: u32) {
        let scale = width as f32 / logo_data::LOGO_W;
        self.fill_outlines(logo_data::LOGO_LETTERS, (x as f32, y as f32), scale, letters);
        self.fill_outlines(logo_data::LOGO_CHEVRON, (x as f32, y as f32), scale, chevron);
    }

    /// The wordmark's height at `width` pixels wide.
    pub fn logo_height(width: i32) -> i32 {
        (width as f32 * logo_data::LOGO_H / logo_data::LOGO_W).ceil() as i32
    }

    pub fn line(&mut self, a: (f32, f32), b: (f32, f32), width: f32, color: u32) {
        let pad = width.ceil() as i32 + 1;
        let r = Rect { left: a.0.min(b.0) as i32 - pad, top: a.1.min(b.1) as i32 - pad, right: a.0.max(b.0) as i32 + pad, bottom: a.1.max(b.1) as i32 + pad };
        let (dx, dy) = (b.0 - a.0, b.1 - a.1);
        let len = (dx * dx + dy * dy).max(1e-6);
        self.shape(&r, |x, y| {
            let t = (((x - a.0) * dx + (y - a.1) * dy) / len).clamp(0.0, 1.0);
            0.5 + width / 2.0 - (x - a.0 - t * dx).hypot(y - a.1 - t * dy)
        }, |_, _| color);
    }

    pub fn text(&mut self, s: &str, r: &Rect, font: isize, color: u32, format: u32) {
        if r.width() <= 0 || r.height() <= 0 {
            return;
        }
        let t = wide(s);
        let mut r = *r;
        // SAFETY: our own DC; its font is put back.
        unsafe {
            let old = SelectObject(self.dc, font);
            SetBkMode(self.dc, 1);
            SetTextColor(self.dc, colorref(color));
            DrawTextW(self.dc, t.as_ptr(), -1, &mut r, format);
            SelectObject(self.dc, old);
        }
    }

    /// The width and height `s` takes, wrapped to `width`.
    pub fn measure(&self, s: &str, font: isize, width: i32, format: u32) -> (i32, i32) {
        let t = wide(s);
        let mut r = Rect::new(0, 0, width, 0);
        // SAFETY: DT_CALCRECT only measures.
        unsafe {
            let old = SelectObject(self.dc, font);
            DrawTextW(self.dc, t.as_ptr(), -1, &mut r, format & !0x8000 | 0x400);
            SelectObject(self.dc, old);
        }
        (r.width(), r.height())
    }

    /// Copies the whole canvas to `dc` at (x, y).
    pub fn show(&self, dc: isize, x: i32, y: i32) {
        // SAFETY: both DCs are valid for the copy.
        unsafe { BitBlt(dc, x, y, self.w, self.h, self.dc, 0, 0, 0x00CC_0020) };
    }
}
impl Drop for Canvas {
    fn drop(&mut self) {
        // SAFETY: our own objects, the bitmap deselected first.
        unsafe {
            SelectObject(self.dc, self.old);
            DeleteObject(self.bitmap);
            DeleteDC(self.dc);
        }
    }
}

/// Paints a window through a canvas in its WM_PAINT.
pub fn paint(h: Hwnd, color: u32, draw: impl FnOnce(&mut Canvas)) {
    let mut p = PaintStruct { dc: 0, erase: 0, rect: Rect::default(), restore: 0, update: 0, reserved: [0; 32] };
    let mut r = Rect::default();
    // SAFETY: called from this window's WM_PAINT.
    unsafe {
        let dc = BeginPaint(h, &mut p);
        GetClientRect(h, &mut r);
        let mut c = Canvas::new(r.width(), r.height(), color);
        draw(&mut c);
        c.show(dc, 0, 0);
        EndPaint(h, &p);
    }
}

/// Draws an owner-drawn control through a canvas that covers it.
pub fn paint_item(d: &DrawItem, color: u32, draw: impl FnOnce(&mut Canvas, Rect)) {
    let mut c = Canvas::new(d.rect.width(), d.rect.height(), color);
    let r = Rect::new(0, 0, c.w, c.h);
    draw(&mut c, r);
    c.show(d.dc, d.rect.left, d.rect.top);
}

// ---------------------------------------------------------------- control colours

static FIELDS: Mutex<Vec<Hwnd>> = Mutex::new(Vec::new());
static BRUSHES: Mutex<Vec<(u32, isize)>> = Mutex::new(Vec::new());

/// Marks a control that sits in a text field, whose ground is the page colour.
pub fn field(h: Hwnd) {
    FIELDS.lock().unwrap_or_else(|p| p.into_inner()).push(h);
    scrolls(h);
}

fn brush(color: u32) -> isize {
    let mut b = BRUSHES.lock().unwrap_or_else(|p| p.into_inner());
    if let Some(x) = b.iter().find(|x| x.0 == color) {
        return x.1;
    }
    // SAFETY: a brush that lives as long as the program.
    let h = unsafe { CreateSolidBrush(colorref(color)) };
    b.push((color, h));
    h
}

/// The answer to WM_CTLCOLOR*: text and ground colours of a standard control that is on
/// a card, or on the page itself when `on_page`.
pub fn control_color(dc: isize, control: Hwnd, muted: bool, on_page: bool) -> isize {
    let t = theme();
    let ground = if on_page || FIELDS.lock().unwrap_or_else(|p| p.into_inner()).contains(&control) { t.bg } else { t.card };
    // SAFETY: the DC comes with the message.
    unsafe {
        SetTextColor(dc, colorref(if muted { t.muted } else { t.ink }));
        SetBkColor(dc, colorref(ground));
    }
    brush(ground)
}

/// WM_MEASUREITEM: the height of a list row.
pub fn measure_item(lp: isize) {
    // SAFETY: MEASUREITEMSTRUCT: itemHeight is its fifth u32.
    unsafe { *(lp as *mut u32).add(4) = px(22) as u32 };
}

/// A row of an owner-drawn list box or drop-down list.
pub fn draw_row(d: &DrawItem) {
    if d.state & 0x1000 != 0 {
        return; // the closed drop-down draws itself
    }
    let t = theme();
    let (len, get) = if d.kind == 3 { (0x149, 0x148) } else { (0x18A, 0x189) };
    paint_item(d, t.bg, |c, r| {
        if d.item == u32::MAX {
            return;
        }
        let on = d.state & 1 != 0;
        if on {
            c.round(&r.inset(px(1), 0), px(5), Fill::Solid(mix(t.series, t.bg, 0.24)), None);
            c.round(&Rect::new(px(1), px(3), px(3), r.height() - px(6)), px(1), Fill::Solid(t.series), None);
        }
        // SAFETY: the list's own text, into a buffer of the length it reports.
        let text = unsafe {
            let n = SendMessageW(d.hwnd, len, d.item as usize, 0).max(0) as usize;
            let mut b = vec![0u16; n + 1];
            SendMessageW(d.hwnd, get, d.item as usize, b.as_mut_ptr() as isize);
            String::from_utf16_lossy(&b[..n])
        };
        c.text(&text, &Rect { left: px(9), ..r }, font(14, false), t.ink, LEFT);
    });
}

// ---------------------------------------------------------------- buttons

#[derive(Clone, Copy, PartialEq)]
pub enum Look {
    Plain,
    Primary,
    Danger,
}

static HOT: AtomicIsize = AtomicIsize::new(0);

pub fn is_hot(h: Hwnd) -> bool {
    HOT.load(Relaxed) == h
}

pub fn button_text(h: Hwnd) -> String {
    let mut b = [0u16; 200];
    // SAFETY: the buffer is passed with its length.
    let n = unsafe { GetWindowTextW(h, b.as_mut_ptr(), b.len() as i32) }.max(0) as usize;
    String::from_utf16_lossy(&b[..n])
}

pub fn draw_button(d: &DrawItem, look: Look, bold: bool) {
    let t = theme();
    paint_item(d, t.card, |c, r| {
        let (off, down, focus, hot) = (d.state & 4 != 0, d.state & 1 != 0, d.state & 0x10 != 0, is_hot(d.hwnd));
        let (mut fill, mut edge, mut ink) = match look {
            Look::Plain => (if hot { mix(t.ink, t.card, 0.06) } else { t.card }, t.line, t.ink),
            Look::Primary => (t.series, t.series, 0xffffff),
            Look::Danger => (0xc62828, 0xc62828, 0xffffff),
        };
        if look != Look::Plain && hot {
            fill = mix(0xffffff, fill, 0.10);
        }
        if down {
            fill = mix(0x000000, fill, 0.12);
        }
        if off {
            (fill, edge, ink) = (mix(fill, t.card, 0.45), mix(edge, t.card, 0.6), mix(ink, t.card, 0.45));
        }
        c.round(&r, px(8), Fill::Solid(fill), Some((if focus { px(2).max(2) } else { 1 }, if focus { if look == Look::Plain { t.series } else { t.ink } } else { edge })));
        c.text(&button_text(d.hwnd), &r.inset(px(6), 0), font(14, bold || look != Look::Plain), ink, CENTER);
    });
}

static BUTTON_PROC: AtomicIsize = AtomicIsize::new(0);
static CHECK_PROC: AtomicIsize = AtomicIsize::new(0);
static COMBO_PROC: AtomicIsize = AtomicIsize::new(0);

fn redraw(h: Hwnd) {
    // SAFETY: our own control.
    unsafe { InvalidateRect(h, std::ptr::null(), 0) };
}

/// Keeps track of the control under the mouse.
fn hover(h: Hwnd, msg: u32) {
    if msg == 0x200 && HOT.swap(h, Relaxed) != h {
        let mut t = TrackMouse { size: std::mem::size_of::<TrackMouse>() as u32, flags: 2, hwnd: h, hover: 0 };
        // SAFETY: TME_LEAVE for our own control.
        unsafe { TrackMouseEvent(&mut t) };
        redraw(h);
    } else if msg == 0x2A3 {
        let _ = HOT.compare_exchange(h, 0, Relaxed, Relaxed);
        redraw(h);
    }
}

unsafe extern "system" fn button_proc(h: Hwnd, msg: u32, wp: usize, lp: isize) -> isize {
    hover(h, msg);
    if msg == 0x14 {
        return 1;
    }
    // SAFETY: the control's own procedure.
    unsafe { CallWindowProcW(BUTTON_PROC.load(Relaxed), h, msg, wp, lp) }
}

/// Gives an owner-drawn button its hover effect.
pub fn style_button(h: Hwnd) {
    // SAFETY: GWLP_WNDPROC of our own button; every button has the same procedure.
    let old = unsafe { SetWindowLongPtrW(h, -4, button_proc as *const () as isize) };
    BUTTON_PROC.store(old, Relaxed);
}

// ---------------------------------------------------------------- check boxes

unsafe extern "system" fn check_proc(h: Hwnd, msg: u32, wp: usize, lp: isize) -> isize {
    hover(h, msg);
    match msg {
        0x0F => {
            let t = theme();
            // SAFETY: BM_GETCHECK and the focus of our own control.
            let (on, focus, enabled) = unsafe { (SendMessageW(h, 0xF0, 0, 0) == 1, GetFocus() == h, IsWindowEnabled(h) != 0) };
            paint(h, t.card, |c| {
                let s = px(18);
                let y = (c.h - s) / 2;
                let edge = if focus || on { t.series } else { mix(t.muted, t.card, 0.7) };
                c.round(&Rect::new(0, y, s, s), px(5), Fill::Solid(if on { t.series } else { t.bg }), Some((if focus && !on { 2 } else { 1 }, edge)));
                if on {
                    let p = |x: f32, v: f32| (x * s as f32, y as f32 + v * s as f32);
                    let w = px(2) as f32;
                    c.line(p(0.24, 0.52), p(0.43, 0.70), w, 0xffffff);
                    c.line(p(0.43, 0.70), p(0.76, 0.32), w, 0xffffff);
                }
                let r = Rect { left: s + px(8), top: 0, right: c.w, bottom: c.h };
                c.text(&button_text(h), &r, font(14, false), if enabled { t.ink } else { t.muted }, LEFT);
            });
            return 0;
        }
        0x14 => return 1,
        _ => {}
    }
    // SAFETY: the control's own procedure; it paints itself on these, so paint over it.
    let r = unsafe { CallWindowProcW(CHECK_PROC.load(Relaxed), h, msg, wp, lp) };
    if matches!(msg, 0xF1 | 0xF3 | 0x201 | 0x202 | 0x100 | 0x101 | 7 | 8 | 0x0A | 0x215) {
        redraw(h);
    }
    r
}

pub fn style_check(h: Hwnd) {
    // SAFETY: as in `style_button`.
    let old = unsafe { SetWindowLongPtrW(h, -4, check_proc as *const () as isize) };
    CHECK_PROC.store(old, Relaxed);
}

// ---------------------------------------------------------------- drop-down lists

unsafe extern "system" fn combo_proc(h: Hwnd, msg: u32, wp: usize, lp: isize) -> isize {
    match msg {
        0x0F => {
            let t = theme();
            // SAFETY: the list's selection and its text, into a buffer of its length.
            let (text, focus) = unsafe {
                let i = SendMessageW(h, 0x147, 0, 0);
                let n = if i < 0 { 0 } else { SendMessageW(h, 0x149, i as usize, 0).max(0) as usize };
                let mut b = vec![0u16; n + 1];
                if i >= 0 {
                    SendMessageW(h, 0x148, i as usize, b.as_mut_ptr() as isize);
                }
                (String::from_utf16_lossy(&b[..n]), GetFocus() == h)
            };
            paint(h, t.card, |c| {
                let r = Rect::new(0, 0, c.w, c.h);
                c.round(&r, px(8), Fill::Solid(t.bg), Some((if focus { px(2).max(2) } else { 1 }, if focus { t.series } else { t.line })));
                c.text(&text, &Rect { left: px(10), right: c.w - px(28), ..r }, font(14, false), t.ink, LEFT);
                let (x, y, s) = ((c.w - px(16)) as f32, c.h as f32 / 2.0, px(4) as f32);
                c.line((x - s, y - s / 2.0), (x, y + s / 2.0), px(2) as f32 * 0.8, t.ink);
                c.line((x, y + s / 2.0), (x + s, y - s / 2.0), px(2) as f32 * 0.8, t.ink);
            });
            return 0;
        }
        0x14 => return 1,
        _ => {}
    }
    // SAFETY: the control's own procedure; it paints parts of itself outside WM_PAINT.
    let r = unsafe { CallWindowProcW(COMBO_PROC.load(Relaxed), h, msg, wp, lp) };
    if matches!(msg, 7 | 8 | 0x0A | 0x100 | 0x101 | 0x111 | 0x200..=0x203 | 0x20A | 0x215 | 0x14B | 0x14E | 0x14F | 0x2A3) {
        redraw(h);
    }
    r
}

/// Styles a drop-down list made with CBS_DROPDOWNLIST | CBS_OWNERDRAWFIXED |
/// CBS_HASSTRINGS, `height` layout pixels high.
pub fn style_combo(h: Hwnd, height: i32) {
    // SAFETY: as in `style_button`; CB_SETITEMHEIGHT of the closed control.
    unsafe {
        let old = SetWindowLongPtrW(h, -4, combo_proc as *const () as isize);
        COMBO_PROC.store(old, Relaxed);
        SendMessageW(h, 0x153, usize::MAX, px(height) as isize - 6);
    }
}

// ---------------------------------------------------------------- popups

const YES: i32 = 6;
const NO: i32 = 2;

struct Popup {
    title: String,
    text: String,
    icon: u32,
    proceed: Option<String>,
    /// Whether the proceed button erases something (red) or not (the accent colour).
    danger: bool,
    card: Rect,
    /// The text's place when it fits and is drawn, not scrolled.
    drawn: Option<Rect>,
    /// The main window, dimmed.
    back: Vec<u32>,
    answer: i32,
}
static POPUP: Mutex<Option<Popup>> = Mutex::new(None);
static OPEN: AtomicIsize = AtomicIsize::new(0);

unsafe extern "system" fn popup_proc(h: Hwnd, msg: u32, wp: usize, lp: isize) -> isize {
    let t = theme();
    match msg {
        0x0F => paint(h, t.bg, |c| {
            let guard = POPUP.lock().unwrap_or_else(|p| p.into_inner());
            let Some(p) = guard.as_ref() else { return };
            let px_ = c.pixels();
            if px_.len() == p.back.len() {
                px_.copy_from_slice(&p.back);
            }
            c.round(&p.card, px(12), Fill::Solid(t.card), Some((1, t.line)));
            let pad = px(18);
            let (x, y) = (p.card.left + pad, p.card.top + pad);
            let badge = Rect::new(x, y, px(26), px(26));
            let (color, mark) = match p.icon {
                0x10 => (t.crit, "✕"),
                0x30 => (t.warn, "!"),
                _ => (t.series, "i"),
            };
            c.round(&badge, px(13), Fill::Solid(color), None);
            c.text(mark, &badge, font(16, true), if p.icon == 0x30 { 0x1a1a19 } else { 0xffffff }, CENTER);
            c.text(&p.title, &Rect { left: x + px(36), top: y, right: p.card.right - pad, bottom: y + px(26) }, font(16, true), t.ink, LEFT);
            if let Some(r) = &p.drawn {
                c.text(&p.text, r, font(14, false), t.ink, WRAP);
            }
        }),
        0x14 => return 1,
        0x2B => {
            // SAFETY: WM_DRAWITEM carries a DRAWITEMSTRUCT that outlives the message.
            let d = unsafe { &*(lp as *const DrawItem) };
            let (asks, danger) = POPUP.lock().unwrap_or_else(|p| p.into_inner()).as_ref().map_or((false, true), |p| (p.proceed.is_some(), p.danger));
            let look = match (d.id as i32 == YES, danger, asks) {
                (true, true, _) => Look::Danger,
                (true, false, _) | (false, _, false) => Look::Primary,
                _ => Look::Plain,
            };
            draw_button(d, look, false);
            return 1;
        }
        0x133..=0x138 => return control_color(wp as isize, lp, false, false),
        0x111 if matches!((wp & 0xFFFF) as i32, YES | NO | 1) && wp >> 16 == 0 => {
            if let Some(p) = POPUP.lock().unwrap_or_else(|p| p.into_inner()).as_mut() {
                p.answer = if (wp & 0xFFFF) as i32 == YES { YES } else { NO };
            }
        }
        // SAFETY: default handling for everything else.
        _ => return unsafe { DefWindowProcW(h, msg, wp, lp) },
    }
    0
}

/// A popup over the dimmed main window, like the app's. `kind` is MessageBox's icon:
/// 0x10 error, 0x30 warning, 0x40 information. With `proceed` it asks: true only for that
/// red button; Cancel has the focus, and Esc, Enter and Space on it all mean no.
pub fn popup(owner: Hwnd, kind: u32, title: &str, text: &str, proceed: Option<&str>) -> bool {
    popup_as(owner, kind, title, text, proceed, true)
}

/// `popup`, with a proceed button in the accent colour when `danger` is false.
pub fn popup_as(owner: Hwnd, kind: u32, title: &str, text: &str, proceed: Option<&str>, danger: bool) -> bool {
    if OPEN.load(Relaxed) != 0 {
        return false; // one at a time: a timer may speak while a question is open
    }
    let t = theme();
    let mut r = Rect::default();
    let mut at = [0i32; 2];
    // SAFETY: our own window; out parameters on the stack.
    unsafe {
        GetClientRect(owner, &mut r);
        ClientToScreen(owner, &mut at);
        // RDW_UPDATENOW | RDW_ALLCHILDREN: finished drawing before it is dimmed.
        RedrawWindow(owner, std::ptr::null(), 0, 0x180);
    }
    let mut c = Canvas::new(r.width(), r.height(), t.bg);
    // SAFETY: reads the main window off the screen.
    unsafe {
        let screen = GetDC(0);
        BitBlt(c.dc, 0, 0, c.w, c.h, screen, at[0], at[1], 0x00CC_0020);
        ReleaseDC(0, screen);
    }
    let back: Vec<u32> = c.pixels().iter().map(|&p| mix(0, p & 0xffffff, 0.55)).collect();
    let (pad, width) = (px(18), px(600).min(c.w - px(40)));
    let (_, tall) = c.measure(text, font(14, false), width - 2 * pad, WRAP);
    let chrome = pad + px(26) + px(12) + px(16) + px(34) + pad;
    let room = c.h - px(40) - chrome;
    let shown = tall.min(room);
    let card = Rect::new((c.w - width) / 2, (c.h - shown - chrome) / 2, width, shown + chrome);
    let body = Rect::new(card.left + pad, card.top + pad + px(38), width - 2 * pad, shown);
    drop(c);
    *POPUP.lock().unwrap_or_else(|p| p.into_inner()) =
        Some(Popup { title: title.into(), text: text.into(), icon: kind, proceed: proceed.map(String::from), danger, card, drawn: (tall <= room).then_some(body), back, answer: 0 });

    static CLASS: AtomicBool = AtomicBool::new(false);
    let class = wide("DewakoPopup");
    // SAFETY: Win32 window creation with valid, NUL-terminated strings; a modal loop on
    // this thread, as MessageBox runs one.
    unsafe {
        let inst = GetModuleHandleW(std::ptr::null());
        if !CLASS.swap(true, Relaxed) {
            let wc = WndClass { size: std::mem::size_of::<WndClass>() as u32, style: 0, proc_: popup_proc, cls_extra: 0, wnd_extra: 0, instance: inst, icon: 0, cursor: LoadCursorW(0, 32512), background: 0, menu: std::ptr::null(), class_name: class.as_ptr(), icon_sm: 0 };
            RegisterClassExW(&wc);
        }
        // WS_POPUP | WS_CLIPCHILDREN, WS_EX_CONTROLPARENT.
        let h = CreateWindowExW(0x1_0000, class.as_ptr(), wide(title).as_ptr(), 0x8200_0000, at[0], at[1], r.width(), r.height(), owner, 0, inst, std::ptr::null());
        if h == 0 {
            *POPUP.lock().unwrap_or_else(|p| p.into_inner()) = None;
            return false;
        }
        OPEN.store(h, Relaxed);
        let child = |class: &str, text: &str, style: u32, r: Rect, id: i32| {
            let x = CreateWindowExW(0, wide(class).as_ptr(), wide(text).as_ptr(), 0x5000_0000 | style, r.left, r.top, r.width(), r.height(), h, id as isize, inst, std::ptr::null());
            SendMessageW(x, 0x30, font(14, false) as usize, 1);
            x
        };
        if tall > room {
            child("EDIT", &text.replace('\n', "\r\n"), 0x20_0000 | 4 | 0x40 | 0x800, body, 100);
        }
        let y = card.bottom - pad - px(34);
        let probe = Canvas::new(1, 1, 0);
        let wide_as = |s: &str| (probe.measure(s, font(14, true), 2000, LEFT).0 + px(30)).max(px(90));
        let mut x = card.left + pad;
        if let Some(p) = proceed {
            style_button(child("BUTTON", p, 0x1_0000 | 0xB, Rect::new(x, y, wide_as(p), px(34)), YES));
            x += wide_as(p) + px(10);
        }
        let close = if proceed.is_none() { "OK" } else if danger { "Cancel" } else { "Close" };
        let safe = child("BUTTON", close, 0x1_0000 | 0xB, Rect::new(x, y, wide_as(close), px(34)), NO);
        style_button(safe);
        drop(probe);
        EnableWindow(owner, 0);
        show_window(h);
        SetForegroundWindow(h);
        SetFocus(safe);
        let mut m = Msg { hwnd: 0, message: 0, wparam: 0, lparam: 0, time: 0, pt: [0, 0], private: 0 };
        let answer = loop {
            let a = POPUP.lock().unwrap_or_else(|p| p.into_inner()).as_ref().map_or(NO, |p| p.answer);
            if a != 0 {
                break a;
            }
            match GetMessageW(&mut m, 0, 0, 0) {
                ..=0 => {
                    PostQuitMessage(0);
                    break NO;
                }
                _ if IsDialogMessageW(h, &m) == 0 => {
                    TranslateMessage(&m);
                    DispatchMessageW(&m);
                }
                _ => {}
            }
        };
        EnableWindow(owner, 1);
        OPEN.store(0, Relaxed);
        DestroyWindow(h);
        SetForegroundWindow(owner);
        *POPUP.lock().unwrap_or_else(|p| p.into_inner()) = None;
        answer == YES
    }
}

fn show_window(h: Hwnd) {
    #[link(name = "user32")]
    unsafe extern "system" {
        fn ShowWindow(h: Hwnd, cmd: i32) -> i32;
        fn UpdateWindow(h: Hwnd) -> i32;
    }
    // SAFETY: our own window.
    unsafe {
        ShowWindow(h, 5);
        UpdateWindow(h);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_wordmark_is_drawn_inside_its_box_with_a_coloured_chevron() {
        let (w, h) = (300, 80);
        let mut c = Canvas::new(w, h, 0x000000);
        c.logo(20, 10, 200, 0xffffff, 0xa974f5);
        let height = Canvas::logo_height(200);
        assert!((37..=41).contains(&height), "{height}");
        let white = c.count(|p| p & 0xffffff == 0xffffff);
        let chevron = c.count(|p| p & 0xffffff == 0xa974f5);
        assert!(white > 2000, "{white}");
        assert!(chevron > 150, "{chevron}");
        // Nothing outside the box: the margin left of x = 20 and below the logo stay blank.
        let all = c.count(|p| p & 0xffffff != 0);
        let mut inside = Canvas::new(w, h, 0x000000);
        inside.logo(20, 10, 200, 0xffffff, 0xa974f5);
        assert_eq!(all, inside.count(|p| p & 0xffffff != 0));
        c.set_pixels(&vec![0; (w * h) as usize]);
        c.logo(20, 10, 200, 0xffffff, 0xa974f5);
        // The "D" has a hole: its middle stays empty.
        let px_at = |c: &mut Canvas, x: i32, y: i32| c.pixels()[(y * w + x) as usize] & 0xffffff;
        let scale = 200.0 / 525.5;
        let (hx, hy) = (20 + (30.0 * scale) as i32, 10 + (50.0 * scale) as i32);
        assert_eq!(px_at(&mut c, hx, hy), 0, "the hole of the D is filled");
        let (sx, sy) = (20 + (9.0 * scale) as i32, 10 + (50.0 * scale) as i32);
        assert_eq!(px_at(&mut c, sx, sy), 0xffffff, "the stem of the D is empty");
    }

    #[test]
    fn colours_mix_and_convert() {
        assert_eq!(mix(0xffffff, 0x000000, 0.5), 0x808080);
        assert_eq!(mix(0x2a78d6, 0xfcfcfb, 1.0), 0x2a78d6);
        assert_eq!(colorref(0x112233), 0x332211);
    }

    #[test]
    fn the_layout_fills_the_screen_and_keeps_the_sidebar() {
        fit((1920, 1060), (1008, 712), 188);
        assert!((place(Rect::new(188, 0, 820, 712)).right - 1920).abs() <= 1);
        let side = place(Rect::new(0, 0, 188, 712));
        assert!((side.right - px(188)).abs() <= 1 && side.bottom > 1000 && side.bottom <= 1061);
        // Neighbours still meet after scaling.
        assert_eq!(place(Rect::new(200, 0, 100, 10)).right, place(Rect::new(300, 0, 100, 10)).left);
        fit((800, 600), (1008, 712), 188);
        assert!(place(Rect::new(188, 0, 820, 712)).right <= 800 && px(712) <= 600, "fits a basic 800x600 screen");
    }

    #[test]
    fn rounded_shapes_cover_their_middle_and_spare_their_corners() {
        let mut c = Canvas::new(40, 40, 0x101010);
        c.round(&Rect::new(0, 0, 40, 40), 12, Fill::Solid(0xff0000), Some((2, 0x00ff00)));
        let p = c.pixels();
        assert_eq!(p[0] & 0xffffff, 0x101010, "corner");
        assert_eq!(p[20 * 40 + 20] & 0xffffff, 0xff0000, "middle");
        assert_eq!(p[20 * 40] & 0xffffff, 0x00ff00, "edge");
        c.line((5.0, 20.0), (35.0, 20.0), 2.0, 0x0000ff);
        assert_eq!(c.pixels()[20 * 40 + 20] & 0xffffff, 0x0000ff);
    }
}
