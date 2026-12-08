//! The speed test's PDF report: drawn here as vector graphics (dials, charts, tables)
//! with the PDF standard fonts, so it needs no other program and looks the same anywhere.

use crate::speedtest::TestResult;
use serde::Deserialize;
use std::fmt::Write as _;

const W: f64 = 595.0; // A4, points
const H: f64 = 842.0;
const MARGIN: f64 = 36.0;
const READ: (f64, f64, f64) = (0.122, 0.561, 1.0); // #1f8fff
const WRITE: (f64, f64, f64) = (0.910, 0.349, 0.047); // #e8590c
const INK: (f64, f64, f64) = (0.043, 0.043, 0.043);
const MUTED: (f64, f64, f64) = (0.373, 0.369, 0.345);
const LINE: (f64, f64, f64) = (0.882, 0.878, 0.851);
const SCALES: [f64; 9] = [50.0, 100.0, 200.0, 500.0, 1000.0, 2000.0, 5000.0, 10000.0, 20000.0];

#[derive(Deserialize, Default)]
#[serde(default)]
pub struct Report {
    pub drive: String,
    /// Label and value pairs for the header: model, interface, target, settings, date.
    pub details: Vec<(String, String)>,
    pub results: Vec<TestResult>,
    pub profile: Vec<(f64, f64)>,
}

/// Helvetica advance widths (per 1000), characters 32 to 126.
const WIDTHS: [u16; 95] = [
    278, 278, 355, 556, 556, 889, 667, 191, 333, 333, 389, 584, 278, 333, 278, 278, 556, 556, 556, 556, 556, 556, 556,
    556, 556, 556, 278, 278, 584, 584, 584, 556, 1015, 667, 667, 722, 722, 667, 611, 778, 722, 278, 500, 667, 556, 833,
    722, 778, 667, 778, 722, 667, 611, 722, 667, 944, 667, 667, 611, 278, 278, 278, 469, 556, 333, 556, 556, 500, 556,
    556, 278, 556, 556, 222, 222, 500, 222, 833, 556, 556, 556, 556, 333, 500, 278, 556, 500, 722, 500, 500, 500, 334,
    260, 334, 584,
];

fn text_width(s: &str, size: f64, bold: bool) -> f64 {
    let units: f64 = s.chars().map(|c| match c as u32 {
        32..=126 => WIDTHS[(c as u32 - 32) as usize] as f64,
        _ => 556.0,
    }).sum();
    units / 1000.0 * size * if bold { 1.06 } else { 1.0 }
}

/// A PDF string in WinAnsi: Latin-1 characters pass, others become "?".
fn pdf_string(s: &str) -> String {
    let mut out = String::from("(");
    for c in s.chars() {
        match c {
            '(' | ')' | '\\' => {
                out.push('\\');
                out.push(c);
            }
            ' '..='~' => out.push(c),
            '\u{a0}'..='\u{ff}' => {
                let _ = write!(out, "\\{:03o}", c as u32);
            }
            '–' | '—' => out.push('-'),
            _ => out.push('?'),
        }
    }
    out.push(')');
    out
}

pub fn speed(v: f64) -> String {
    if !v.is_finite() || v <= 0.0 {
        "0".into()
    } else if v >= 100.0 {
        format!("{}", v.round())
    } else if v >= 10.0 {
        format!("{v:.1}")
    } else {
        format!("{v:.2}")
    }
}

pub fn iops(n: f64) -> String {
    if !n.is_finite() || n <= 0.0 {
        "0".into()
    } else if n >= 1e6 {
        format!("{:.2}M", n / 1e6)
    } else if n >= 1e3 {
        format!("{:.1}k", n / 1e3)
    } else {
        format!("{}", n.round())
    }
}

pub fn latency(us: f64) -> String {
    if us >= 1e6 {
        format!("{:.2} s", us / 1e6)
    } else if us >= 1000.0 {
        format!("{:.2} ms", us / 1000.0)
    } else {
        format!("{} \u{b5}s", us.round())
    }
}

fn scale_for(v: f64) -> f64 {
    SCALES.iter().copied().find(|&s| v <= s).unwrap_or(SCALES[SCALES.len() - 1])
}

fn label(r: &TestResult) -> String {
    let block = if r.block >= 1 << 20 { format!("{} MB", r.block >> 20) } else { format!("{} KB", r.block >> 10) };
    format!("{} {block}, Q{}", if r.random { "Random" } else { "Sequential" }, r.depth)
}

/// One page's drawing commands, in a top-left coordinate system.
#[derive(Default)]
struct Page {
    ops: String,
}

impl Page {
    fn y(&self, y: f64) -> f64 {
        H - y
    }
    fn stroke_color(&mut self, c: (f64, f64, f64)) {
        let _ = writeln!(self.ops, "{:.3} {:.3} {:.3} RG", c.0, c.1, c.2);
    }
    fn fill_color(&mut self, c: (f64, f64, f64)) {
        let _ = writeln!(self.ops, "{:.3} {:.3} {:.3} rg", c.0, c.1, c.2);
    }
    fn width(&mut self, w: f64, round: bool) {
        let _ = writeln!(self.ops, "{w:.2} w {} J", if round { 1 } else { 0 });
    }
    fn line(&mut self, x1: f64, y1: f64, x2: f64, y2: f64) {
        let _ = writeln!(self.ops, "{x1:.2} {:.2} m {x2:.2} {:.2} l S", self.y(y1), self.y(y2));
    }
    fn rect(&mut self, x: f64, y: f64, w: f64, h: f64, fill: bool) {
        let _ = writeln!(self.ops, "{x:.2} {:.2} {w:.2} {h:.2} re {}", self.y(y + h), if fill { "f" } else { "S" });
    }
    fn polyline(&mut self, points: &[(f64, f64)]) {
        for (i, (x, y)) in points.iter().enumerate() {
            let _ = write!(self.ops, "{x:.2} {:.2} {} ", self.y(*y), if i == 0 { "m" } else { "l" });
        }
        self.ops.push_str("S\n");
    }
    fn polygon(&mut self, points: &[(f64, f64)]) {
        for (i, (x, y)) in points.iter().enumerate() {
            let _ = write!(self.ops, "{x:.2} {:.2} {} ", self.y(*y), if i == 0 { "m" } else { "l" });
        }
        self.ops.push_str("h f\n");
    }
    /// A clockwise arc (screen coordinates, degrees from the x axis) as Bézier curves.
    fn arc(&mut self, cx: f64, cy: f64, r: f64, from: f64, to: f64) {
        let steps = ((to - from) / 90.0).ceil().max(1.0) as usize;
        let step = (to - from) / steps as f64;
        let p = |deg: f64| {
            let a = deg.to_radians();
            (cx + r * a.cos(), cy + r * a.sin())
        };
        let (x0, y0) = p(from);
        let _ = write!(self.ops, "{x0:.2} {:.2} m ", self.y(y0));
        for i in 0..steps {
            let a0 = (from + step * i as f64).to_radians();
            let a1 = (from + step * (i + 1) as f64).to_radians();
            let k = 4.0 / 3.0 * ((a1 - a0) / 4.0).tan() * r;
            let (s0, c0, s1, c1) = (a0.sin(), a0.cos(), a1.sin(), a1.cos());
            let (x1, y1) = (cx + r * c0 - k * s0, cy + r * s0 + k * c0);
            let (x3, y3) = (cx + r * c1, cy + r * s1);
            let (x2, y2) = (x3 + k * s1, y3 - k * c1);
            let _ = write!(self.ops, "{x1:.2} {:.2} {x2:.2} {:.2} {x3:.2} {:.2} c ", self.y(y1), self.y(y2), self.y(y3));
        }
        self.ops.push_str("S\n");
    }
    fn disc(&mut self, cx: f64, cy: f64, r: f64) {
        let k = 0.5523 * r;
        let y = self.y(cy);
        let _ = write!(self.ops, "{:.2} {y:.2} m ", cx + r);
        for (a, b, c) in [
            ((cx + r, y + k), (cx + k, y + r), (cx, y + r)),
            ((cx - k, y + r), (cx - r, y + k), (cx - r, y)),
            ((cx - r, y - k), (cx - k, y - r), (cx, y - r)),
            ((cx + k, y - r), (cx + r, y - k), (cx + r, y)),
        ] {
            let _ = write!(self.ops, "{:.2} {:.2} {:.2} {:.2} {:.2} {:.2} c ", a.0, a.1, b.0, b.1, c.0, c.1);
        }
        self.ops.push_str("f\n");
    }
    /// Text with its baseline at `y`; `align` 0 left, 1 centre, 2 right.
    fn text(&mut self, x: f64, y: f64, s: &str, size: f64, bold: bool, align: u8, color: (f64, f64, f64)) {
        let w = text_width(s, size, bold);
        let x = match align {
            1 => x - w / 2.0,
            2 => x - w,
            _ => x,
        };
        self.fill_color(color);
        let _ = writeln!(self.ops, "BT /{} {size:.1} Tf {x:.2} {:.2} Td {} Tj ET", if bold { "F2" } else { "F1" }, self.y(y), pdf_string(s));
    }

    /// A speedometer like the app's: 240° sweep, ticks, scale labels, needle, value.
    fn dial(&mut self, cx: f64, cy: f64, r: f64, value: f64, max: f64, color: (f64, f64, f64), sub: &str) {
        let (start, sweep) = (150.0, 240.0);
        let thick = r * 0.16;
        self.stroke_color(LINE);
        self.width(thick, true);
        self.arc(cx, cy, r, start, start + sweep);
        let share = (value / max).clamp(0.0, 1.0);
        if share > 0.0 {
            self.stroke_color(color);
            self.arc(cx, cy, r, start, start + (sweep * share).max(0.5));
        }
        for i in 0..=20 {
            let deg = (start + sweep * i as f64 / 20.0).to_radians();
            let major = i % 5 == 0;
            let (a, b) = (r - thick / 2.0 - r * if major { 0.2 } else { 0.12 }, r - thick / 2.0 - r * 0.04);
            self.stroke_color(if major { INK } else { MUTED });
            self.width(if major { 1.2 } else { 0.6 }, false);
            self.line(cx + a * deg.cos(), cy + a * deg.sin(), cx + b * deg.cos(), cy + b * deg.sin());
            if major && r >= 40.0 {
                let l = r - thick / 2.0 - r * 0.36;
                let v = max * i as f64 / 20.0;
                let t = if v >= 1000.0 { format!("{}k", (v / 100.0).round() / 10.0) } else { format!("{}", (v * 10.0).round() / 10.0) };
                self.text(cx + l * deg.cos(), cy + l * deg.sin() + r * 0.05, &t, r * 0.11, false, 1, MUTED);
            }
        }
        let a = (start + sweep * share).to_radians();
        self.stroke_color(color);
        self.width(r * 0.05, true);
        self.line(cx - r * 0.12 * a.cos(), cy - r * 0.12 * a.sin(), cx + r * 0.8 * a.cos(), cy + r * 0.8 * a.sin());
        self.fill_color(color);
        self.disc(cx, cy, r * 0.07);
        self.text(cx, cy + r * 0.55, &speed(value), r * 0.3, true, 1, INK);
        self.text(cx, cy + r * 0.78, sub, r * 0.13, false, 1, MUTED);
    }

    fn trace(&mut self, x: f64, y: f64, w: f64, h: f64, samples: &[f64], color: (f64, f64, f64), name: &str) {
        self.stroke_color(LINE);
        self.width(0.5, false);
        self.rect(x, y, w, h, false);
        self.text(x + 4.0, y + 10.0, name, 7.5, true, 0, INK);
        let top = samples.iter().copied().fold(0.0, f64::max) * 1.15;
        if samples.len() < 2 || top <= 0.0 {
            self.text(x + w / 2.0, y + h / 2.0 + 3.0, "no samples", 7.0, false, 1, MUTED);
            return;
        }
        self.text(x + w - 4.0, y + 10.0, &format!("peak {} MB/s", speed(top / 1.15)), 7.0, false, 2, MUTED);
        let (px, py, pw, ph) = (x + 4.0, y + 14.0, w - 8.0, h - 18.0);
        let pts: Vec<(f64, f64)> = samples.iter().enumerate()
            .map(|(i, v)| (px + pw * i as f64 / (samples.len() - 1) as f64, py + ph - ph * v / top)).collect();
        let mut area = pts.clone();
        area.push((px + pw, py + ph));
        area.push((px, py + ph));
        let light = (1.0 - (1.0 - color.0) * 0.18, 1.0 - (1.0 - color.1) * 0.18, 1.0 - (1.0 - color.2) * 0.18);
        self.fill_color(light);
        self.polygon(&area);
        self.stroke_color(color);
        self.width(1.0, true);
        self.polyline(&pts);
    }
}

fn header(page: &mut Page, report: &Report, title: &str) -> f64 {
    page.fill_color(READ);
    page.rect(0.0, 0.0, W, 6.0, true);
    page.text(MARGIN, 40.0, title, 18.0, true, 0, INK);
    page.text(W - MARGIN, 40.0, "Dewako Storage Suite", 9.0, false, 2, MUTED);
    page.text(MARGIN, 58.0, &report.drive, 11.0, true, 0, INK);
    let mut y = 74.0;
    for pair in report.details.chunks(2) {
        for (i, (k, v)) in pair.iter().enumerate() {
            let x = MARGIN + i as f64 * (W - 2.0 * MARGIN) / 2.0;
            page.text(x, y, &format!("{k}:"), 8.5, true, 0, MUTED);
            page.text(x + text_width(&format!("{k}: "), 8.5, true), y, v, 8.5, false, 0, INK);
        }
        y += 12.0;
    }
    page.stroke_color(LINE);
    page.width(0.8, false);
    page.line(MARGIN, y, W - MARGIN, y);
    y + 14.0
}

fn same(a: &TestResult, b: &TestResult) -> bool {
    a.random == b.random && a.block == b.block && a.depth == b.depth
}

/// The pages of the report.
fn pages(report: &Report) -> Vec<Page> {
    let mut first = Page::default();
    let mut y = header(&mut first, report, "Drive speed test");
    let results = &report.results;
    let max = scale_for(results.iter().map(|r| r.mb_s).fold(0.0, f64::max));

    // Dials: reads on one row, writes on the next.
    let cols = 4.0;
    let cell = (W - 2.0 * MARGIN) / cols;
    for write in [false, true] {
        let row: Vec<&TestResult> = results.iter().filter(|r| r.write == write).collect();
        if row.is_empty() {
            continue;
        }
        let color = if write { WRITE } else { READ };
        first.fill_color(color);
        first.rect(MARGIN, y - 9.0, 3.0, 11.0, true);
        first.text(MARGIN + 7.0, y, if write { "Write" } else { "Read" }, 11.0, true, 0, color);
        y += 8.0;
        for (i, r) in row.iter().enumerate() {
            let cx = MARGIN + cell * (i as f64 + 0.5);
            first.text(cx, y + 10.0, &label(r), 8.0, true, 1, INK);
            if r.error.is_some() && r.bytes == 0 {
                first.text(cx, y + 60.0, "failed", 10.0, true, 1, (0.816, 0.231, 0.231));
                continue;
            }
            first.dial(cx, y + 62.0, 46.0, r.mb_s, max, color, &format!("MB/s \u{b7} {} IOPS", iops(r.iops)));
        }
        y += 112.0;
    }

    // The table: one row per kind of test, read and write side by side.
    let kinds: Vec<&TestResult> = results.iter().enumerate()
        .filter(|(i, r)| results.iter().position(|q| same(q, r)) == Some(*i)).map(|(_, r)| r).collect();
    let x0 = MARGIN;
    let cols_x = [x0 + 150.0, x0 + 200.0, x0 + 250.0, x0 + 300.0, x0 + 375.0, x0 + 425.0, x0 + 475.0, x0 + 523.0];
    y += 6.0;
    first.text(x0, y, "Results", 11.0, true, 0, INK);
    y += 16.0;
    first.text((cols_x[0] + cols_x[3]) / 2.0 - 20.0, y, "Read", 9.0, true, 1, READ);
    first.text((cols_x[4] + cols_x[7]) / 2.0 - 20.0, y, "Write", 9.0, true, 1, WRITE);
    y += 12.0;
    first.text(x0, y, "Test", 8.0, true, 0, MUTED);
    for (i, h) in ["MB/s", "IOPS", "Latency", "p99", "MB/s", "IOPS", "Latency", "p99"].iter().enumerate() {
        first.text(cols_x[i], y, h, 8.0, true, 2, MUTED);
    }
    y += 5.0;
    first.stroke_color(LINE);
    first.width(0.6, false);
    first.line(x0, y, W - MARGIN, y);
    for k in &kinds {
        y += 15.0;
        first.text(x0, y, &label(k), 9.0, true, 0, INK);
        for (side, write) in [(0, false), (4, true)] {
            match results.iter().find(|r| same(r, k) && r.write == write) {
                Some(r) if !(r.error.is_some() && r.bytes == 0) => {
                    first.text(cols_x[side], y, &speed(r.mb_s), 10.0, true, 2, INK);
                    first.text(cols_x[side + 1], y, &iops(r.iops), 9.0, false, 2, INK);
                    first.text(cols_x[side + 2], y, &latency(r.mean_us), 9.0, false, 2, INK);
                    first.text(cols_x[side + 3], y, &latency(r.p99_us), 9.0, false, 2, INK);
                }
                Some(_) => first.text(cols_x[side + 3], y, "failed", 9.0, false, 2, (0.816, 0.231, 0.231)),
                None => first.text(cols_x[side + 3], y, "-", 9.0, false, 2, MUTED),
            }
        }
        y += 5.0;
        first.line(x0, y, W - MARGIN, y);
    }

    // Latency in detail.
    y += 22.0;
    first.text(x0, y, "Latency and CPU", 11.0, true, 0, INK);
    y += 14.0;
    let lx = [x0 + 190.0, x0 + 245.0, x0 + 300.0, x0 + 355.0, x0 + 410.0, x0 + 465.0, x0 + 523.0];
    first.text(x0, y, "Test", 8.0, true, 0, MUTED);
    for (i, h) in ["Mean", "p50", "p99", "p99.9", "Max", "CPU", "Seconds"].iter().enumerate() {
        first.text(lx[i], y, h, 8.0, true, 2, MUTED);
    }
    y += 5.0;
    first.line(x0, y, W - MARGIN, y);
    for r in results {
        y += 13.0;
        let color = if r.write { WRITE } else { READ };
        first.fill_color(color);
        first.rect(x0, y - 7.0, 3.0, 9.0, true);
        first.text(x0 + 7.0, y, &format!("{} {}", label(r), if r.write { "write" } else { "read" }), 8.5, false, 0, INK);
        let cells = [latency(r.mean_us), latency(r.p50_us), latency(r.p99_us), latency(r.p999_us), latency(r.max_us),
            format!("{:.1}%", r.cpu), format!("{:.1}", r.seconds)];
        for (i, c) in cells.iter().enumerate() {
            first.text(lx[i], y, c, 8.5, false, 2, INK);
        }
        if let Some(e) = &r.error {
            y += 11.0;
            first.text(x0 + 7.0, y, &format!("Error: {e}"), 7.5, false, 0, (0.816, 0.231, 0.231));
        }
    }

    // Page two: speed over time, and the profile across the drive.
    let mut second = Page::default();
    let mut y = header(&mut second, report, "Speed over time");
    let (gap, tw, th) = (12.0, (W - 2.0 * MARGIN - 12.0) / 2.0, 92.0);
    for (i, r) in results.iter().enumerate() {
        let (cx, cy) = (MARGIN + (i % 2) as f64 * (tw + gap), y + (i / 2) as f64 * (th + gap));
        let name = format!("{} {}", label(r), if r.write { "write" } else { "read" });
        second.trace(cx, cy, tw, th, &r.samples, if r.write { WRITE } else { READ }, &name);
    }
    y += results.len().div_ceil(2) as f64 * (th + gap) + 4.0;
    second.text(MARGIN, y, "Each point is the speed over 200 ms.", 8.0, false, 0, MUTED);
    if report.profile.len() >= 2 {
        y += 26.0;
        second.text(MARGIN, y, "Read speed across the drive", 11.0, true, 0, INK);
        y += 8.0;
        let (x, w, h) = (MARGIN + 34.0, W - 2.0 * MARGIN - 34.0, 160.0);
        let top = report.profile.iter().map(|p| p.1).fold(0.0, f64::max) * 1.1;
        second.stroke_color(LINE);
        second.width(0.5, false);
        for f in [0.0, 0.5, 1.0] {
            let gy = y + h - h * f;
            second.line(x, gy, x + w, gy);
            second.text(x - 4.0, gy + 3.0, &speed(top * f), 7.5, false, 2, MUTED);
        }
        let pts: Vec<(f64, f64)> = report.profile.iter().map(|p| (x + w * p.0 / 100.0, y + h - h * p.1 / top.max(1e-9))).collect();
        second.stroke_color(READ);
        second.width(1.4, true);
        second.polyline(&pts);
        second.text(x, y + h + 12.0, "Start of drive", 8.0, false, 0, MUTED);
        second.text(x + w, y + h + 12.0, "End", 8.0, false, 2, MUTED);
        second.text(MARGIN, y + h + 26.0, &format!("MB/s, 32 MB read at each of {} places.", report.profile.len()), 8.0, false, 0, MUTED);
    }
    vec![first, second]
}

/// The whole PDF file.
pub fn render(report: &Report) -> Vec<u8> {
    let pages = pages(report);
    let mut objects: Vec<String> = Vec::new();
    // 1 catalog, 2 page tree, 3 and 4 fonts, then a page and its contents for each page.
    let kids: Vec<String> = (0..pages.len()).map(|i| format!("{} 0 R", 5 + i * 2)).collect();
    objects.push("<< /Type /Catalog /Pages 2 0 R >>".into());
    objects.push(format!("<< /Type /Pages /Kids [{}] /Count {} >>", kids.join(" "), pages.len()));
    objects.push("<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica /Encoding /WinAnsiEncoding >>".into());
    objects.push("<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica-Bold /Encoding /WinAnsiEncoding >>".into());
    for (i, page) in pages.iter().enumerate() {
        objects.push(format!(
            "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 {W} {H}] /Resources << /Font << /F1 3 0 R /F2 4 0 R >> >> /Contents {} 0 R >>",
            6 + i * 2
        ));
        objects.push(format!("<< /Length {} >>\nstream\n{}endstream", page.ops.len(), page.ops));
    }
    // Offsets are byte positions, so build as bytes.
    let mut offsets = Vec::new();
    let mut bytes: Vec<u8> = Vec::new();
    bytes.extend_from_slice(b"%PDF-1.4\n%\xe2\xe3\xcf\xd3\n");
    for (i, o) in objects.iter().enumerate() {
        offsets.push(bytes.len());
        bytes.extend_from_slice(format!("{} 0 obj\n{o}\nendobj\n", i + 1).as_bytes());
    }
    let xref = bytes.len();
    let mut table = format!("xref\n0 {}\n0000000000 65535 f \n", objects.len() + 1);
    for o in offsets {
        let _ = write!(table, "{o:010} 00000 n \n");
    }
    let _ = write!(table, "trailer\n<< /Size {} /Root 1 0 R >>\nstartxref\n{xref}\n%%EOF\n", objects.len() + 1);
    bytes.extend_from_slice(table.as_bytes());
    bytes
}

#[tauri::command(async)]
pub fn save_speed_pdf(path: String, report: Report) -> Result<(), String> {
    let is_pdf = std::path::Path::new(&path).extension().is_some_and(|e| e.eq_ignore_ascii_case("pdf"));
    if !is_pdf {
        return Err("Save the report as a .pdf file.".into());
    }
    if report.results.is_empty() {
        return Err("There are no results to save yet.".into());
    }
    std::fs::write(&path, render(&report)).map_err(|e| format!("Could not save the report: {e}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample() -> Report {
        let mk = |write: bool, random: bool, block: u32, depth: u32, mb_s: f64| TestResult {
            name: String::new(), write, random, block, depth, mb_s, iops: mb_s * 1e6 / block as f64, bytes: 1,
            seconds: 3.0, mean_us: 250.0, p50_us: 240.0, p99_us: 900.0, p999_us: 1500.0, max_us: 2500.0, cpu: 1.5,
            samples: (0..15).map(|i| mb_s * (0.9 + 0.01 * i as f64)).collect(), error: None,
        };
        let mut results = Vec::new();
        for write in [false, true] {
            results.push(mk(write, false, 1 << 20, 8, if write { 1665.0 } else { 3339.0 }));
            results.push(mk(write, false, 1 << 20, 1, 2126.0));
            results.push(mk(write, true, 4096, 32, 471.0));
            results.push(mk(write, true, 4096, 1, 43.9));
        }
        Report {
            drive: "SAMSUNG MZVKW512HMJP (disk 1)".into(),
            details: vec![("Tested".into(), "6 Dec 2026, 13:39".into()), ("Target".into(), "test file on D: (256 MB)".into())],
            results,
            profile: (0..64).map(|i| (i as f64 * 100.0 / 63.0, 3000.0 - i as f64 * 10.0)).collect(),
        }
    }

    #[test]
    fn the_cross_reference_table_points_at_every_object() {
        let pdf = render(&sample());
        // Everything after the binary marker line is ASCII; offsets are byte positions.
        let text = String::from_utf8_lossy(&pdf).into_owned();
        assert!(pdf.starts_with(b"%PDF-1.4"));
        assert!(text.ends_with("%%EOF\n"));
        let start: usize = text.rsplit("startxref\n").next().unwrap().lines().next().unwrap().parse().unwrap();
        assert!(pdf[start..].starts_with(b"xref"));
        let table = std::str::from_utf8(&pdf[start..]).unwrap();
        let offsets: Vec<usize> = table.lines().skip(3).take_while(|l| l.ends_with(" n ")).map(|l| l[..10].parse().unwrap()).collect();
        assert_eq!(offsets.len(), 4 + 2 * 2);
        for (i, o) in offsets.iter().enumerate() {
            assert!(pdf[*o..].starts_with(format!("{} 0 obj", i + 1).as_bytes()), "object {}", i + 1);
        }
        assert!(text.contains("/Count 2"));
    }

    #[test]
    fn stream_lengths_match() {
        let pdf = render(&sample());
        let text = String::from_utf8_lossy(&pdf);
        for part in text.split("<< /Length ").skip(1) {
            let length: usize = part.split(' ').next().unwrap().parse().unwrap();
            let body = part.split_once("stream\n").unwrap().1;
            assert_eq!(&body.as_bytes()[length..length + 9], b"endstream");
        }
    }

    #[test]
    fn strings_are_escaped_and_latin1() {
        assert_eq!(pdf_string("a(b)c\\"), "(a\\(b\\)c\\\\)");
        assert_eq!(pdf_string("78 \u{b5}s \u{b7}"), "(78 \\265s \\267)");
        assert_eq!(pdf_string("☃"), "(?)");
    }

    #[test]
    fn numbers_match_the_app() {
        assert_eq!(speed(3356.4), "3356");
        assert_eq!(speed(52.31), "52.3");
        assert_eq!(iops(161085.0), "161.1k");
        assert_eq!(latency(2489.0), "2.49 ms");
        assert_eq!(scale_for(3339.0), 5000.0);
    }

    #[test]
    fn only_pdf_paths_and_only_with_results() {
        assert!(save_speed_pdf("x.html".into(), sample()).is_err());
        assert!(save_speed_pdf("x.pdf".into(), Report::default()).is_err());
        let path = std::env::temp_dir().join(format!("dewako-speed-report-{}.pdf", std::process::id()));
        save_speed_pdf(path.to_string_lossy().into_owned(), sample()).unwrap();
        assert!(std::fs::read(&path).unwrap().starts_with(b"%PDF"));
        if std::env::var("DEWAKO_KEEP_PDF").is_ok() {
            println!("PDF {}", path.display());
        } else {
            std::fs::remove_file(path).ok();
        }
    }
}
