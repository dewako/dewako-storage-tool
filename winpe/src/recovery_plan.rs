//! The recovery window's "Plan changes" page and its disk maps.
//!
//! A queue of partition changes is built on a copy of the disk's layout, previewed, and
//! only then run, all by the engine's planner (`app_lib::ops::plan_*`): the same checks,
//! journal and recovery as the desktop app's planner. Nothing is written before
//! "Make the changes" and a warning that lists every step.
use super::*;

/// What can be queued, and what the page's hint line says about it.
pub(super) const PLANS: [(&str, &str, &str); 11] = [
    ("extend", "Extend into the free space after it", "Uses the nearest unallocated space after it. Partitions in between are moved to the end of that space first."),
    ("resize", "Resize", "Size: the new size in MB. NTFS and exFAT."),
    ("left", "Move to the start of the free space before it", "The volume cannot be used while it is copied."),
    ("right", "Move to the end of the free space after it", "The volume cannot be used while it is copied."),
    ("move", "Move to a position", "Size: where it should start, in MB from the start of the disk."),
    ("create", "Create a partition in unallocated space", "Select an Unallocated row. Size in MB, empty = all of it."),
    ("format", "Format", "Erases every file on it. File system and label apply."),
    ("delete", "Delete", "Erases the partition and every file on it."),
    ("label", "Change the label", "Type the new label."),
    ("letter", "Assign a drive letter", "Type a free letter, D to Z."),
    ("unletter", "Remove the drive letter", ""),
];

/// A disk's layout as analysed, and the changes queued on it.
#[derive(Default)]
pub(super) struct Planning {
    base: Value,
    pub(super) ops: Vec<Value>,
    /// The queue applied to `base`, with the problems found.
    plan: Value,
    /// The rows listed: the layout after the queue.
    rows: Vec<Value>,
}

// ---------------------------------------------------------------- disk maps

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

/// The rows a map shows, and the one selected in the list that goes with it.
fn map_rows(id: i32) -> (Vec<Value>, Option<usize>) {
    match id {
        ID_P_MAP => (with(|s| s.parts.clone()).unwrap_or_default(), list_sel(ID_P_LIST)),
        ID_Q_AFTER => (with(|s| s.planning.rows.clone()).unwrap_or_default(), list_sel(ID_Q_LIST)),
        _ => (plan_rows(&with(|s| s.planning.base.clone()).unwrap_or_default()), None),
    }
}

fn row_sizes(rows: &[Value]) -> Vec<u64> {
    rows.iter().map(|r| r["size"].as_u64().unwrap_or(0)).collect()
}

pub(super) fn draw_map(d: &DrawItem) {
    let (rows, selected) = map_rows(d.id as i32);
    let disk = disk_at(if d.id as i32 == ID_P_MAP { ID_P_DISK } else { ID_Q_DISK });
    let accent = disk.and_then(|d| d["number"].as_u64()).map_or(style::theme().series, style::drive_accent);
    style::paint_item(d, style::theme().card, |c, r| {
        for (i, ((x0, x1), row)) in spans(&row_sizes(&rows), r.width(), px(CELL)).into_iter().zip(&rows).enumerate() {
            look::block(c, &Rect { left: x0, top: 0, right: x1 - px(3), bottom: r.bottom }, row, accent, selected == Some(i));
        }
    });
}

/// Selects the row clicked on a map in the list that goes with it.
pub(super) fn map_click(map: i32, list: i32) {
    let h = item(map);
    let (mut p, mut r) = ([0i32; 2], Rect::default());
    // SAFETY: out parameters on the stack; our own control.
    unsafe {
        GetCursorPos(&mut p);
        ScreenToClient(h, &mut p);
        GetClientRect(h, &mut r);
    }
    if let Some(i) = spans(&row_sizes(&map_rows(map).0), r.right, px(CELL)).iter().position(|s| (s.0..s.1).contains(&p[0])) {
        list_select(list, i);
    }
    redraw(map);
}

// ---------------------------------------------------------------- the queue

/// A planner layout as list rows: its partitions and free space, in disk order.
fn plan_rows(layout: &Value) -> Vec<Value> {
    if !layout.is_object() {
        return Vec::new();
    }
    let mut rows: Vec<Value> = layout["parts"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|p| {
            let mut r = p.clone();
            r["size"] = p["length"].clone();
            r["type"] = p["kind"].clone();
            r
        })
        .collect();
    rows.extend(ops::plan_free(layout).iter().map(|r| json!({"free": true, "offset": r.0, "size": r.1})));
    rows.sort_by_key(|r| r["offset"].as_u64().unwrap_or(0));
    rows
}

/// Reads the chosen disk again and starts an empty queue.
pub(super) fn load() {
    let (base, why) = match disk_at(ID_Q_DISK) {
        None => (Value::Null, "No disk is chosen.".to_string()),
        Some(d) if d["style"] == "RAW" => (Value::Null, "This disk is not initialized. Initialize it on the Partitions page first.".into()),
        Some(d) => match ops::plan_base(d["number"].as_u64().unwrap_or(0) as u32) {
            Ok(b) => (b, String::new()),
            Err(e) => (Value::Null, e),
        },
    };
    with(|s| s.planning = Planning { base, ..Planning::default() });
    show(None);
    if !why.is_empty() {
        set_text(ID_Q_TEXT, &why);
    }
}

/// Simulates the queue and shows the layout it leads to, the steps and any problem.
pub(super) fn show(select: Option<&str>) {
    let (base, queue) = with(|s| (s.planning.base.clone(), s.planning.ops.clone())).unwrap_or_default();
    let plan = if base.is_object() { ops::plan_simulate(&base, &queue).unwrap_or(Value::Null) } else { Value::Null };
    let rows = plan_rows(plan["layouts"].as_array().and_then(|l| l.last()).unwrap_or(&base));
    list_fill(ID_Q_LIST, &rows.iter().map(row_line).collect::<Vec<_>>());
    if let Some(i) = select.and_then(|k| rows.iter().position(|r| r["key"] == k)) {
        list_select(ID_Q_LIST, i);
    }
    let steps: Vec<String> = plan["steps"]
        .as_array()
        .into_iter()
        .flatten()
        .enumerate()
        .map(|(i, s)| format!("{}. {}  –  {}", i + 1, s["summary"].as_str().unwrap_or(""), s["target"].as_str().unwrap_or("")))
        .collect();
    list_fill(ID_Q_QUEUE, &if steps.is_empty() { vec!["(nothing queued: select a row, choose a change, then Add to the queue)".into()] } else { steps });
    set_text(ID_Q_TEXT, &describe(&plan));
    with(|s| {
        s.planning.rows = rows;
        s.planning.plan = plan;
    });
    redraw(ID_Q_NOW);
    redraw(ID_Q_AFTER);
}

/// Why a plan cannot run: the errors of the plan itself and of its steps from `first`.
fn problems(plan: &Value, first: usize) -> Vec<String> {
    let steps = plan["steps"].as_array().into_iter().flatten().skip(first).flat_map(|s| s["issues"].as_array().into_iter().flatten());
    plan["issues"]
        .as_array()
        .into_iter()
        .flatten()
        .chain(steps)
        .filter(|i| i["severity"] == "error")
        .filter_map(|i| i["message"].as_str().map(String::from))
        .collect()
}

/// The problems of a plan, then what its steps do, in plain words.
fn describe(plan: &Value) -> String {
    let mut lines: Vec<String> = problems(plan, 0).iter().map(|p| format!("PROBLEM: {p}")).collect();
    for (n, s) in plan["steps"].as_array().into_iter().flatten().enumerate() {
        for c in s["consequences"].as_array().into_iter().flatten().filter_map(|c| c.as_str()) {
            lines.push(format!("{}. {c}", n + 1));
        }
    }
    lines.join("\r\n")
}

/// What the page's fields ask for.
struct Wanted<'a> {
    action: &'a str,
    mb: Option<u64>,
    fs: &'a str,
    label: &'a str,
    letter: &'a str,
}

/// The operations one change means for the row it is made on.
fn operations(layout: &Value, queue: &[Value], row: &Value, want: &Wanted) -> Result<Vec<Value>, String> {
    if (row["free"] == true) != (want.action == "create") {
        return Err(if want.action == "create" { "Select an \"Unallocated\" row for Create, not a partition." } else { "That row is unallocated space. Select a partition, or choose Create." }.into());
    }
    let key = row["key"].as_str().unwrap_or("");
    let bytes = want.mb.unwrap_or(0).checked_mul(1 << 20).ok_or("That number is too large.")?;
    let at = row["offset"].as_u64().unwrap_or(0);
    let one = match want.action {
        "extend" => return ops::plan_extend(layout, key),
        "left" | "right" => ops::plan_move_to_edge(layout, key, want.action == "right")?,
        "resize" if want.mb.is_none() => return Err("Type the new size in MB.".into()),
        "move" if want.mb.is_none() => return Err("Type where the partition should start, in MB.".into()),
        // The end falls on a 1 MB boundary, wherever the partition starts.
        "resize" => {
            let end = at.checked_add(bytes).and_then(|e| e.checked_next_multiple_of(1 << 20)).ok_or("That number is too large.")?;
            json!({"op": "resize", "key": key, "length": end - at})
        }
        "move" => json!({"op": "move", "key": key, "offset": bytes}),
        "create" => {
            // A key no other partition of the plan has.
            let n = queue.iter().filter_map(|o| o["key"].as_str()?.strip_prefix('n')?.parse::<u32>().ok()).max().unwrap_or(0) + 1;
            json!({"op": "create", "key": format!("n{n}"), "offset": at, "length": if bytes == 0 { row["size"].clone() } else { json!(bytes) }, "fs": want.fs, "label": want.label})
        }
        "format" => json!({"op": "format", "key": key, "fs": want.fs, "label": want.label}),
        "label" => json!({"op": "label", "key": key, "label": want.label}),
        "letter" => json!({"op": "letter", "key": key, "letter": want.letter}),
        other => json!({"op": other, "key": key}), // delete, unletter
    };
    Ok(vec![one])
}

pub(super) fn add() {
    if busy() {
        return;
    }
    let (base, mut queue, plan) = with(|s| (s.planning.base.clone(), s.planning.ops.clone(), s.planning.plan.clone())).unwrap_or_default();
    if !base.is_object() {
        return error("This disk's layout could not be read, so nothing can be planned on it.");
    }
    let Some(row) = list_sel(ID_Q_LIST).and_then(|i| with(|s| s.planning.rows.get(i).cloned()).flatten()) else {
        return error("Select a row first: a partition, or unallocated space for Create.");
    };
    let Ok(mb) = megabytes(ID_Q_SIZE) else { return };
    let (label, letter) = (text(ID_Q_LABEL), text(ID_Q_LETTER));
    let want = Wanted {
        action: PLANS[combo_sel(ID_Q_ACT).unwrap_or(0).min(PLANS.len() - 1)].0,
        mb,
        fs: ["NTFS", "exFAT", "FAT32"][combo_sel(ID_Q_FS).unwrap_or(0).min(2)],
        label: label.trim(),
        letter: letter.trim().trim_end_matches(':'),
    };
    let before = queue.len();
    match operations(plan["layouts"].as_array().and_then(|l| l.last()).unwrap_or(&base), &queue, &row, &want) {
        Ok(new) => queue.extend(new),
        Err(e) => return error(&e),
    }
    // A change that cannot be done is refused here, with the reason, and not queued.
    match ops::plan_simulate(&base, &queue) {
        Ok(p) if p["valid"] == true => {}
        Ok(p) => return error(&format!("That cannot be added:\n\n{}", problems(&p, before).join("\n\n"))),
        Err(e) => return error(&e),
    }
    with(|s| s.planning.ops = queue);
    set_text(ID_Q_SIZE, "");
    show(row["key"].as_str());
}

/// Takes the selected change (or the last) off the queue, and everything queued after
/// it: later changes were checked against the layout the earlier ones lead to.
pub(super) fn remove() {
    let n = with(|s| s.planning.ops.len()).unwrap_or(0);
    if n > 0 && !busy() {
        let at = list_sel(ID_Q_QUEUE).unwrap_or(n - 1).min(n - 1);
        with(|s| s.planning.ops.truncate(at));
        show(None);
    }
}

pub(super) fn clear() {
    if !busy() {
        with(|s| s.planning.ops.clear());
        show(None);
    }
}

pub(super) fn run() {
    if busy() {
        return;
    }
    let (base, queue, plan) = with(|s| (s.planning.base.clone(), s.planning.ops.clone(), s.planning.plan.clone())).unwrap_or_default();
    if queue.is_empty() {
        return error("Nothing is queued. Choose a change and press Add to the queue first.");
    }
    let guarded = plan["protected"] == true;
    let steps = plan["steps"].as_array().cloned().unwrap_or_default();
    let list: Vec<String> = steps
        .iter()
        .enumerate()
        .map(|(i, s)| format!("{}. {}{}\n    {}", i + 1, s["summary"].as_str().unwrap_or(""), if s["destructive"] == true { "  – ERASES DATA" } else { "" }, s["target"].as_str().unwrap_or("")))
        .collect();
    let erases = if steps.iter().any(|s| s["destructive"] == true) { "\n\nEVERY FILE on the partitions marked ERASES DATA is lost. This cannot be undone." } else { "" };
    let system = if guarded { "\n\nThis changes a PROTECTED partition, which the computer or its recovery tools may rely on." } else { "" };
    let power = if steps.iter().any(|s| s["mode"] == "offline") {
        "\n\nHave a backup, and keep the computer plugged in. An interrupted move can be continued, but until then that volume cannot be used."
    } else {
        ""
    };
    if !warn(&format!("Make {} change{} on disk {}, {}?\n\n{}{erases}{system}{power}", list.len(), if list.len() == 1 { "" } else { "s" }, base["number"], base["model"].as_str().unwrap_or("").trim(), list.join("\n")), "Make the changes") {
        return;
    }
    begin(Active::Plan, &format!("Planned changes on disk {}", base["number"]));
    if let Err(e) = ops::plan_execute(base["number"].as_u64().unwrap_or(0) as u32, base["id"].as_str().unwrap_or("").into(), &queue, if guarded { "protected" } else { "yes" }.into()) {
        end(&format!("The changes did not start: {e}"), true);
    }
}

/// Shows a running plan's progress, and its end.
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
        let mut line = format!("Step {} of {}: {} – {}", s["step"], s["steps"], s["summary"].as_str().unwrap_or(""), s["stage"].as_str().unwrap_or(""));
        if let Some(pct) = pct {
            line += &format!("  {pct:.1}%  ({} of {}, {}/s)", gb(done), gb(total), gb(p["bytes_per_second"].as_f64().unwrap_or(0.0) as u64));
        }
        return status(&line, pct);
    }
    match s["error"].as_str() {
        Some(e) => end(&format!("{e}\n\nChanges before this step are done; changes after it were not started. A step left unfinished is listed under Interrupted jobs."), true),
        None => end("Every change is done, and each was checked afterwards.", false),
    }
    refresh_jobs();
}

pub(super) fn hint() {
    set_text(ID_Q_HINT, PLANS[combo_sel(ID_Q_ACT).unwrap_or(0).min(PLANS.len() - 1)].2);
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

    /// 4 GB GPT: a 1000 MB data partition, a 500 MB recovery one right after it, free space.
    fn layout() -> Value {
        let part = |key: &str, offset: u64, length: u64, kind: &str| {
            json!({"key": key, "number": 1, "offset": offset << 20, "length": length << 20, "kind": kind, "ordinary": kind == "Basic data",
                "fs": "NTFS", "label": "", "letter": "", "locked": false, "encrypted": false, "logical": false, "fs_ok": true,
                "min_length": 100u64 << 20, "bins": [], "bin_bytes": 0, "planned": false})
        };
        json!({"number": 1, "id": "x", "windows_id": "x", "model": "Test", "style": "GPT", "sector": 512, "size": 4096u64 << 20,
            "usable": [17408, (4096u64 << 20) - 16896], "capacity": 128, "system": false, "readonly": false, "table_ok": true,
            "parts": [part("p1", 1, 1000, "Basic data"), part("p2", 1001, 500, "Recovery")], "reserved": [], "used_letters": []})
    }

    #[test]
    fn every_change_the_page_offers_is_one_the_engine_accepts() {
        let l = layout();
        let rows = plan_rows(&l);
        assert!(rows.len() == 3 && rows[2]["free"] == true && rows[1]["type"] == "Recovery" && rows[1]["size"] == 500u64 << 20);
        for (action, _, _) in PLANS {
            // (row, size) each change is made with: p2 is the one with room around it.
            let (row, mb) = match action {
                "create" => (2, None),
                "right" | "move" => (1, Some(2000)),
                "left" => continue, // nothing free before either
                _ => (0, Some(500)),
            };
            let want = Wanted { action, mb, fs: "NTFS", label: "Data", letter: "K" };
            let queue = operations(&l, &[], &rows[row], &want).unwrap_or_else(|e| panic!("{action}: {e}"));
            let p = ops::plan_simulate(&l, &queue).unwrap();
            if action == "unletter" {
                assert!(p["valid"] == false, "it has no letter");
            } else {
                assert!(p["valid"] == true, "{action}: {:?}", problems(&p, 0));
            }
        }
    }

    #[test]
    fn extending_over_a_recovery_partition_needs_the_stronger_word() {
        let l = layout();
        let want = |action, mb| Wanted { action, mb, fs: "NTFS", label: "", letter: "" };
        let rows = plan_rows(&l);
        let queue = operations(&l, &[], &rows[0], &want("extend", None)).unwrap();
        assert_eq!(queue.iter().map(|o| o["op"].as_str().unwrap()).collect::<Vec<_>>(), ["move", "resize"]);
        let p = ops::plan_simulate(&l, &queue).unwrap();
        assert!(p["valid"] == true && p["protected"] == true);
        // A bad size is explained; a wrong row and an empty size are refused.
        let queue = operations(&l, &[], &rows[0], &want("resize", Some(3000))).unwrap();
        let bad = ops::plan_simulate(&l, &queue).unwrap();
        assert!(describe(&bad).contains("PROBLEM: It cannot grow that far"), "{}", describe(&bad));
        assert!(operations(&l, &[], &rows[0], &want("create", None)).is_err());
        assert!(operations(&l, &[], &rows[2], &want("delete", None)).is_err());
        assert!(operations(&l, &[], &rows[0], &want("resize", None)).is_err());
        assert!(operations(&l, &[], &rows[0], &want("resize", Some(u64::MAX))).is_err());
    }
}
