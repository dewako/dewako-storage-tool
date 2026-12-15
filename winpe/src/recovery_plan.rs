//! The partition map of the Partitions page, and the progress of an interrupted partition
//! change being continued from Interrupted jobs (the engine's planner runs it).
use super::*;

/// Where each row of a disk map is drawn, left to right, as (start, end) pixels. Every
/// row gets at least `least` pixels, so a small partition can still be seen and
/// clicked; the rest is shared by size.
pub(super) fn spans(sizes: &[u64], width: i32, least: i32) -> Vec<(i32, i32)> {
    if sizes.is_empty() || width <= 0 {
        return Vec::new();
    }
    let least = least.min(width / sizes.len() as i32);
    let spare = f64::from(width - least * sizes.len() as i32);
    let total = sizes.iter().map(|&s| s as f64).sum::<f64>().max(1.0);
    let (mut x, mut out) = (0.0, Vec::new());
    for &s in sizes {
        let end = x + f64::from(least) + spare * s as f64 / total;
        out.push((f64::round(x) as i32, end.round() as i32));
        x = end;
    }
    out
}

/// The least width of a row on a map.
const CELL: i32 = 66;

fn row_sizes(rows: &[Value]) -> Vec<u64> {
    rows.iter().map(|r| r["size"].as_u64().unwrap_or(0)).collect()
}

pub(super) fn draw_map(d: &DrawItem) {
    let (rows, selected) = (with(|s| s.parts.clone()).unwrap_or_default(), list_sel(ID_P_LIST));
    let accent = disk_at(ID_P_DISK).and_then(|d| d["number"].as_u64()).map_or(style::theme().series, style::drive_accent);
    style::paint_item(d, style::theme().card, |c, r| {
        for (i, ((x0, x1), row)) in spans(&row_sizes(&rows), r.width(), px(CELL)).into_iter().zip(&rows).enumerate() {
            look::block(c, &Rect { left: x0, top: 0, right: x1 - px(3), bottom: r.bottom }, row, accent, selected == Some(i));
        }
    });
}

/// Selects the row clicked on the map in the partition list.
pub(super) fn map_click() {
    let h = item(ID_P_MAP);
    let (mut p, mut r) = ([0i32; 2], Rect::default());
    // SAFETY: out parameters on the stack; our own control.
    unsafe {
        GetCursorPos(&mut p);
        ScreenToClient(h, &mut p);
        GetClientRect(h, &mut r);
    }
    let rows = with(|s| s.parts.clone()).unwrap_or_default();
    if let Some(i) = spans(&row_sizes(&rows), r.right, px(CELL)).iter().position(|s| (s.0..s.1).contains(&p[0])) {
        list_select(ID_P_LIST, i);
    }
    redraw(ID_P_MAP);
}

/// Shows the progress of a partition change being continued, and its end.
pub(super) fn tick() {
    let s = ops::plan_status();
    let lines = s["log"].as_array().cloned().unwrap_or_default();
    let seen = with(|s| s.log_seen).unwrap_or(0).min(lines.len());
    for l in &lines[seen..] {
        log(&format!("  {}", l.as_str().unwrap_or("")));
    }
    with(|s| s.log_seen = lines.len());
    if s["running"] == true {
        let p = &s["progress"];
        let (done, total) = (p["done"].as_u64().unwrap_or(0), p["total"].as_u64().unwrap_or(0));
        let pct = (total > 0).then(|| done as f64 * 100.0 / total as f64);
        let mut line = format!("{} – {}", s["summary"].as_str().unwrap_or(""), s["stage"].as_str().unwrap_or(""));
        if let Some(pct) = pct {
            line += &format!("  {pct:.1}%  ({} of {}, {}/s)", gb(done), gb(total), gb(p["bytes_per_second"].as_f64().unwrap_or(0.0) as u64));
        }
        return status(&line, pct);
    }
    match s["error"].as_str() {
        Some(e) => end(&format!("{e}\n\nIt is listed under Interrupted jobs again if it is still unfinished."), true),
        None => end("The change is finished and was checked afterwards.", false),
    }
    refresh_jobs();
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_partition_can_be_seen_and_clicked_on_the_map() {
        // 16 MB next to 2 TB: the small one still gets its least width.
        let s = spans(&[16 << 20, 2 << 40, 500 << 20], 720, 58);
        assert_eq!((s[0].0, s[2].1), (0, 720));
        assert!(s.iter().all(|c| c.1 - c.0 >= 58), "{s:?}");
        assert!(s.windows(2).all(|c| c[0].1 == c[1].0));
        // More partitions than fit: they share the width.
        assert!(spans(&[1; 100], 720, 58).last().unwrap().1 <= 720);
        assert!(spans(&[], 720, 58).is_empty());
    }
}
