//! The recovery window's "Recover files" page: lists files deleted from an NTFS, FAT32
//! or exFAT volume that its file table still names, and copies the chosen ones to a
//! volume on another disk. The same engine as the app's Recovery tab
//! (`app_lib::ops::undelete_*`); the source volume is only ever opened for reading, and
//! nothing can be saved to the disk the files were deleted from.
use super::*;

/// The most files shown at once; "Recover all listed" still takes every match.
const SHOWN: usize = 3000;

#[derive(Default)]
pub(super) struct Found {
    /// The volumes in the two drop-down lists: (disk, letter).
    sources: Vec<(u64, String)>,
    targets: Vec<(u64, String)>,
    /// What the last search found, and the volume it was made on.
    files: Vec<Value>,
    from: Option<(u64, String)>,
    /// Whether that search had to leave something out or unchecked.
    incomplete: bool,
    /// The indexes into `files` that match the filter.
    matching: Vec<usize>,
}

/// Reasons shown for files that were not recovered; the log box cannot take thousands.
const REASONS: usize = 200;

/// What to say after a recovery. It only promises what exists: saved files to open
/// only when some were saved, and only the reasons that are actually listed.
fn restored_summary(saved: u64, folder: &str, failed: usize, stopped: bool, doubts: Doubts) -> String {
    let mut text = String::from(if stopped { "Stopped. " } else { "" });
    match saved {
        0 => text += "No files were saved.",
        1 => text += &format!("1 file was saved to {folder}."),
        _ => text += &format!("{saved} files were saved to {folder}."),
    }
    if failed > REASONS {
        text += &format!(" {failed} could not be recovered (the log gives the reasons for the first {REASONS}).");
    } else if failed > 0 {
        text += &format!(" {failed} could not be recovered (the log says why).");
    }
    let Doubts { overwritten, unchecked, corrupt } = doubts;
    if overwritten > 0 && overwritten as u64 >= saved {
        text += " None of them was recovered intact: their space had been reused (the log names them).";
    } else if overwritten > 0 {
        let what = if overwritten == 1 { "1 of them came from reused space and is".to_string() } else { format!("{overwritten} of them came from reused space and are") };
        text += &format!(" {what} probably not the original (the log names them).");
    }
    if unchecked > 0 {
        text += &format!(" {unchecked} could not be checked against the drive's records.");
    }
    if corrupt > 0 {
        let what = if corrupt == 1 { "1 file did not read back as written and was".to_string() } else { format!("{corrupt} files did not read back as written and were") };
        text += &format!(" {what} removed.");
    }
    text += match (saved, failed) {
        (0, _) => "",
        (1, 0) => " Open it to check its content.",
        (1, _) => " Open the saved file to check its content.",
        (_, 0) => " Open them to check their content.",
        _ => " Open the saved files to check their content.",
    };
    text
}

/// Saved files that cannot be called recovered, and copies that had to be removed.
#[derive(Default, Clone, Copy)]
struct Doubts {
    overwritten: usize,
    unchecked: u64,
    corrupt: usize,
}

/// How a recovery ended, as `message` shows it: 0x10 nothing was recovered intact, 0x30
/// only part of what was asked or nothing to vouch for it, 0x40 all of it.
fn restored_kind(saved: u64, failed: usize, stopped: bool, doubts: Doubts) -> u32 {
    match saved {
        0 => 0x10,
        _ if doubts.overwritten as u64 >= saved => 0x10,
        _ if failed > 0 || stopped || doubts.overwritten > 0 || doubts.unchecked > 0 || doubts.corrupt > 0 => 0x30,
        _ => 0x40,
    }
}

/// "1 file", "0 files", "3 files".
fn file_count(n: usize) -> String {
    if n == 1 { "1 file".into() } else { format!("{n} files") }
}

/// "1 deleted file is", "0 deleted files are".
fn deleted_are(n: usize) -> String {
    if n == 1 { "1 deleted file is".into() } else { format!("{n} deleted files are") }
}

/// What a finished search says.
fn found_summary(n: usize, incomplete: bool) -> String {
    if n == 0 {
        return if incomplete {
            "No deleted files were found in the parts of this volume that could be searched.".into()
        } else {
            "No deleted files are still recorded on this volume.".into()
        };
    }
    format!("{} still recorded. \"good\" means the space was not reused since; it does not prove the content is intact. \"unverified\" files may have been in pieces.", deleted_are(n))
}

/// The line above the list: how many are recorded and how many the filter leaves.
fn count_line(all: usize, total: usize, letter: &str, incomplete: bool) -> String {
    if all == 0 && incomplete {
        return format!("No deleted files found in the searched parts of {letter}:.");
    }
    let matching = if total == 1 { "match" } else { "matches" };
    let rest = if total > SHOWN { format!("; the first {SHOWN} are shown.") } else { ".".into() };
    format!("{} still recorded on {letter}:, {total} {matching}{rest}", deleted_are(all))
}

/// The question before a recovery.
fn recover_question(n: usize, size: &str, from: &str, to: &str) -> String {
    let (what, copied) = if n == 1 { ("1 deleted file".to_string(), "is") } else { (format!("{n} deleted files"), "are") };
    format!("Recover {what}?\n\nUp to {size} from {from}: {copied} copied to {to}:\\Dewako_Recovered. {from}: is only read.")
}

pub(super) enum Outcome {
    Listed(Vec<Value>, Vec<String>, (u64, String)),
    Restored(Value),
}

static RESULT: Mutex<Option<Result<Outcome, String>>> = Mutex::new(None);

/// Every volume with a letter, as (disk, letter, text for the list, can be written to).
fn volumes(disks: &[Value]) -> Vec<(u64, String, String, bool)> {
    let mut out = Vec::new();
    for d in disks {
        for p in d["partitions"].as_array().into_iter().flatten() {
            let (Some(letter), Some(disk)) = (p["letter"].as_str().filter(|l| !l.is_empty()), d["number"].as_u64()) else { continue };
            let free = p["free"].as_u64().map(|f| format!(", {} free", gb(f))).unwrap_or_default();
            let readable = searchable(p["fs"].as_str().unwrap_or(""));
            let what = if readable { p["fs"].as_str().unwrap_or("").to_string() } else { format!("CANNOT BE SEARCHED ({})", unsearchable(p["fs"].as_str().unwrap_or(""))) };
            out.push((
                disk,
                letter.to_string(),
                format!("{letter}:  {}  {what}  {}{free}  –  disk {disk}, {}", p["label"].as_str().unwrap_or(""), gb(p["size"].as_u64().unwrap_or(0)), d["model"].as_str().unwrap_or("").trim()),
                // A write-protected disk can be chosen: writing is allowed when confirmed.
                readable && d["system"] != true,
            ));
        }
    }
    out
}

/// The file systems whose deleted files can be listed.
fn searchable(fs: &str) -> bool {
    ["NTFS", "FAT32", "exFAT"].contains(&fs)
}

/// Why a volume cannot be searched, in a few words.
fn unsearchable(fs: &str) -> String {
    if fs.is_empty() {
        "Windows cannot read its file system: damaged, locked or unknown".into()
    } else {
        format!("{fs} is not supported")
    }
}

/// Fills both lists after the disks were read. A finished search stays.
pub(super) fn fill() {
    let disks = with(|s| s.disks.clone()).unwrap_or_default();
    let all = volumes(&disks);
    let targets: Vec<_> = all.iter().filter(|v| v.3).collect();
    let keep = |id, old: Option<Vec<(u64, String)>>, new: Vec<(u64, String)>| {
        let was = combo_sel(id).and_then(|i| old.and_then(|o| o.get(i).cloned()));
        was.and_then(|w| new.iter().position(|n| *n == w)).unwrap_or(0)
    };
    let of = |v: &(u64, String, String, bool)| (v.0, v.1.clone());
    let a = keep(ID_F_FROM, with(|s| s.found.sources.clone()), all.iter().map(of).collect());
    let mut b = keep(ID_F_TO, with(|s| s.found.targets.clone()), targets.iter().map(|v| of(v)).collect());
    // Saving is only possible to another disk, so one is chosen to begin with.
    let from = all.get(a).map(|v| v.0);
    if targets.get(b).map(|v| v.0) == from {
        b = targets.iter().position(|v| Some(v.0) != from).unwrap_or(b);
    }
    combo_fill(ID_F_FROM, &all.iter().map(|v| v.2.clone()).collect::<Vec<_>>(), a);
    combo_fill(ID_F_TO, &targets.iter().map(|v| v.2.clone()).collect::<Vec<_>>(), b);
    with(|s| {
        s.found.sources = all.iter().map(of).collect();
        s.found.targets = targets.iter().map(|v| of(v)).collect();
    });
    filter();
}

fn file_line(f: &Value) -> String {
    format!("[{}]  {}  {}\\{}", f["condition"].as_str().unwrap_or("?"), gb_or_kb(f["size"].as_u64().unwrap_or(0)), f["folder"].as_str().unwrap_or(""), f["name"].as_str().unwrap_or(""))
}

fn gb_or_kb(b: u64) -> String {
    if b < 1_000_000 { format!("{} KB", b.div_ceil(1000)) } else { gb(b) }
}

/// The files whose folder or name contains `text`, whatever its case.
fn matches(files: &[Value], text: &str) -> Vec<usize> {
    let want = text.trim().to_lowercase();
    files
        .iter()
        .enumerate()
        .filter(|(_, f)| want.is_empty() || format!("{}\\{}", f["folder"].as_str().unwrap_or(""), f["name"].as_str().unwrap_or("")).to_lowercase().contains(&want))
        .map(|(i, _)| i)
        .collect()
}

/// Lists the files that match the "contains" box.
pub(super) fn filter() {
    let want = text(ID_F_FILTER);
    let Some((lines, total, all, from, incomplete)) = with(|s| {
        let m = matches(&s.found.files, &want);
        let lines: Vec<String> = m.iter().take(SHOWN).map(|&i| file_line(&s.found.files[i])).collect();
        let total = m.len();
        s.found.matching = m;
        (lines, total, s.found.files.len(), s.found.from.clone(), s.found.incomplete)
    }) else {
        return;
    };
    list_fill(ID_F_LIST, &lines);
    set_text(
        ID_F_COUNT,
        &match from {
            None => "Nothing searched yet.".into(),
            Some((_, l)) => count_line(all, total, &l, incomplete),
        },
    );
}

fn chosen(id: i32, list: fn(&Found) -> &Vec<(u64, String)>) -> Option<(u64, String)> {
    let i = combo_sel(id)?;
    with(|s| list(&s.found).get(i).cloned()).flatten()
}

pub(super) fn search() {
    if busy() {
        return;
    }
    let Some((disk, letter)) = chosen(ID_F_FROM, |f| &f.sources) else {
        return error("Choose the volume the files were deleted from. A volume without a drive letter needs one first (Partitions, Assign a drive letter).");
    };
    let fs = with(|s| s.disks.iter().filter(|d| d["number"].as_u64() == Some(disk)).flat_map(|d| d["partitions"].as_array().cloned().unwrap_or_default()).find(|p| p["letter"] == letter.as_str()).map(|p| p["fs"].as_str().unwrap_or("").to_string())).flatten();
    if let Some(fs) = fs.filter(|fs| !searchable(fs)) {
        return error(&format!("{letter}: cannot be searched: {}. Nothing on it was changed.", unsearchable(&fs)));
    }
    with(|s| s.found = Found { sources: std::mem::take(&mut s.found.sources), targets: std::mem::take(&mut s.found.targets), ..Found::default() });
    filter();
    begin(Active::Files, &format!("Looking for deleted files on {letter}:"));
    *RESULT.lock().unwrap_or_else(|p| p.into_inner()) = None;
    std::thread::spawn(move || {
        let r = ops::undelete_scan(disk as u32, &letter).map(|mut found| {
            let warnings = found["warnings"].as_array().into_iter().flatten().filter_map(|w| w.as_str().map(String::from)).collect();
            let files = found["files"].as_array_mut().map(std::mem::take).unwrap_or_default();
            Outcome::Listed(files, warnings, (disk, letter))
        });
        *RESULT.lock().unwrap_or_else(|p| p.into_inner()) = Some(r);
    });
}

/// The (id, size) of what a recovery takes: every match, or the `picked` lines of the list.
fn to_recover(f: &Found, all: bool, picked: &[usize]) -> Vec<(u32, u64)> {
    let take = |m: &usize| f.files.get(*m).map(|v| (v["id"].as_u64().unwrap_or(0) as u32, v["size"].as_u64().unwrap_or(0)));
    if all {
        f.matching.iter().filter_map(take).collect()
    } else {
        picked.iter().filter_map(|&i| f.matching.get(i)).filter_map(take).collect()
    }
}

/// Recovers the selected files, or every file that matches.
pub(super) fn recover(all: bool) {
    if busy() {
        return;
    }
    let picked = list_selected(ID_F_LIST);
    let Some((from, files)) = with(|s| {
        let f = &s.found;
        f.from.clone().map(|from| (from, to_recover(f, all, &picked)))
    })
    .flatten() else {
        return error("Press Find deleted files first.");
    };
    if files.is_empty() {
        return error("Select files in the list first (Ctrl or Shift for several), or use Recover all listed.");
    }
    let Some((disk, letter)) = chosen(ID_F_TO, |f| &f.targets) else {
        return error("There is no volume to save to. Connect a USB drive, then press Refresh on the Disks page.");
    };
    if disk == from.0 {
        return error("Save to a volume on ANOTHER disk: writing to the disk the files were deleted from can destroy them. Connect a USB drive, then press Refresh on the Disks page.");
    }
    let bytes: u64 = files.iter().map(|f| f.1).sum();
    // The device that is asked about: a replacement under the same number is refused.
    let locked = with(|s| s.disks.iter().find(|d| d["number"].as_u64() == Some(disk) && d["readonly"] == true).map(|d| d["instance"].as_str().unwrap_or("").to_string())).flatten();
    let protected = locked.is_some();
    let mut question = recover_question(files.len(), &gb_or_kb(bytes), &from.1, &letter);
    if protected {
        question += &format!("\n\nDisk {disk} is write-protected. Writing to it will be allowed until restart.");
    }
    if !warn(&question, "Recover") {
        return;
    }
    begin(Active::Files, &format!("Recovering {} from {}:", file_count(files.len()), from.1));
    *RESULT.lock().unwrap_or_else(|p| p.into_inner()) = None;
    std::thread::spawn(move || {
        let ids = files.into_iter().map(|f| f.0).collect();
        let allowed = match &locked {
            Some(instance) => ops::allow_writing(disk as u32, instance).map(|()| std::thread::sleep(std::time::Duration::from_millis(1500))),
            None => Ok(()),
        };
        let r = allowed.and_then(|()| ops::undelete_recover(from.0 as u32, &from.1, ids, &letter)).map(Outcome::Restored);
        *RESULT.lock().unwrap_or_else(|p| p.into_inner()) = Some(r);
    });
}

pub(super) fn tick() {
    let Some(r) = RESULT.lock().unwrap_or_else(|p| p.into_inner()).take() else {
        let (done, total) = ops::undelete_progress();
        return if total > 0 {
            status(&format!("Recovering: {done} of {}", file_count(total as usize)), Some(f64::from(done) * 100.0 / f64::from(total)));
        } else {
            status("Reading the file table. This can take a few minutes.", None);
        };
    };
    match r {
        Ok(Outcome::Listed(files, warnings, from)) => {
            let n = files.len();
            with(|s| (s.found.files, s.found.from, s.found.incomplete) = (files, Some(from), !warnings.is_empty()));
            for w in &warnings {
                log(&format!("  warning: {w}"));
            }
            let found = found_summary(n, !warnings.is_empty());
            let warned = if warnings.is_empty() { String::new() } else { format!("INCOMPLETE OR UNCHECKED: {} ", warnings.join(" ")) };
            // A search that worked but is incomplete is a warning, not a failure.
            finish(&format!("{warned}{found}"), if warnings.is_empty() { 0x40 } else { 0x30 });
        }
        Ok(Outcome::Restored(r)) => {
            let failed = r["failed"].as_array().cloned().unwrap_or_default();
            for f in failed.iter().take(REASONS) {
                log(&format!("  not recovered: {}", f.as_str().unwrap_or("")));
            }
            let saved = r["saved"].as_u64().unwrap_or(0);
            let stopped = r["stopped"] == true;
            let named = |key: &str| r[key].as_array().cloned().unwrap_or_default();
            let (overwritten, corrupt) = (named("overwritten"), named("corrupt"));
            for (what, names) in [("from reused space", &overwritten), ("did not read back, removed", &corrupt)] {
                for n in names.iter().take(REASONS) {
                    log(&format!("  {what}: {}", n.as_str().unwrap_or("")));
                }
            }
            let doubts = Doubts { overwritten: overwritten.len(), unchecked: r["unchecked"].as_u64().unwrap_or(0), corrupt: corrupt.len() };
            let summary = restored_summary(saved, r["folder"].as_str().unwrap_or(""), failed.len(), stopped, doubts);
            finish(&summary, restored_kind(saved, failed.len(), stopped, doubts));
        }
        Err(e) => end(&format!("It failed: {e}"), true),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The real path from a finished search to "Recover all", on hidden controls:
    /// `tick` -> `finish` -> `refresh_disks` -> `fill` -> `filter`. Nothing touches the
    /// filter box, and no disk is written (the disk list is only read).
    #[test]
    fn a_finished_search_fills_the_list_and_recover_all_takes_it_without_a_filter_change() {
        let make = |class: &str, parent: Hwnd, id: i32, style: u32| {
            let (class, title) = (w(class), w(""));
            // SAFETY: standard window classes, on the thread that uses them.
            let h = unsafe { CreateWindowExW(0, class.as_ptr(), title.as_ptr(), style, 0, 0, 400, 300, parent, id as isize, 0, std::ptr::null()) };
            assert_ne!(h, 0, "control {id} was not created");
            h
        };
        const CHILD: u32 = 0x4000_0000;
        let main = make("STATIC", 0, 0, 0);
        make("LISTBOX", main, ID_F_LIST, CHILD | 0x0800); // LBS_EXTENDEDSEL
        make("EDIT", main, ID_F_FILTER, CHILD);
        make("STATIC", main, ID_F_COUNT, CHILD);
        MAIN.store(main, Relaxed);
        *STATE.lock().unwrap() = Some(State { pages: vec![], disks: vec![], parts: vec![], jobs: vec![], found: Found::default(), archive: None, active: Active::Files, log_seen: 0, last_phase: String::new() });
        let listed = || {
            // SAFETY: LB_GETCOUNT on the list box made above.
            unsafe { SendMessageW(item(ID_F_LIST), 0x18B, 0, 0) }
        };

        filter(); // what `search` does before it starts: nothing to list yet
        assert_eq!(listed(), 0);

        let files = vec![json!({"id": 7, "size": 10, "folder": "a", "name": "one.txt", "condition": "good"}), json!({"id": 9, "size": 20, "folder": "", "name": "two.txt", "condition": "good"})];
        *RESULT.lock().unwrap() = Some(Ok(Outcome::Listed(files, vec![], (0, "E".into()))));
        tick();

        assert_eq!(listed(), 2, "the files are not in the list");
        assert_eq!(with(|s| to_recover(&s.found, true, &[])).unwrap(), [(7, 10), (9, 20)], "Recover all has nothing to take");
        assert_eq!(with(|s| to_recover(&s.found, false, &[1])).unwrap(), [(9, 20)]);
        assert_eq!(text(ID_F_COUNT), "2 deleted files are still recorded on E:, 2 matches.");
    }

    #[test]
    fn volumes_are_offered_by_disk_and_protected_ones_not_as_targets() {
        let disks = [
            json!({"number": 0, "model": "Inside", "readonly": false, "system": false, "partitions": [
                {"letter": "C", "label": "Windows", "fs": "NTFS", "size": 1u64 << 38, "free": 1u64 << 30}, {"letter": "", "fs": "FAT32", "size": 1}]}),
            json!({"number": 1, "model": "Recovery USB", "readonly": false, "system": true, "partitions": [{"letter": "D", "fs": "FAT32", "size": 1u64 << 33, "free": null}]}),
        ];
        let v = volumes(&disks);
        assert_eq!(v.iter().map(|v| (v.0, v.1.as_str(), v.3)).collect::<Vec<_>>(), [(0, "C", true), (1, "D", false)]);
        assert!(v[0].2.contains("free") && v[0].2.contains("Inside"));
    }

    /// (saved, failed, stopped) with the whole summary and the status each must give.
    #[test]
    fn every_way_a_recovery_can_end_is_described_and_marked_truthfully() {
        let cases = [
            (0, 0, false, 0x10, "No files were saved."),
            (0, 2, false, 0x10, "No files were saved. 2 could not be recovered (the log says why)."),
            (3, 2, false, 0x30, "3 files were saved to F:\\x. 2 could not be recovered (the log says why). Open the saved files to check their content."),
            (3, 0, false, 0x40, "3 files were saved to F:\\x. Open them to check their content."),
            (1, 0, false, 0x40, "1 file was saved to F:\\x. Open it to check its content."),
            (1, 2, false, 0x30, "1 file was saved to F:\\x. 2 could not be recovered (the log says why). Open the saved file to check its content."),
            (1, 0, true, 0x30, "Stopped. 1 file was saved to F:\\x. Open it to check its content."),
            (0, 0, true, 0x10, "Stopped. No files were saved."),
            (0, 4, true, 0x10, "Stopped. No files were saved. 4 could not be recovered (the log says why)."),
            (3, 0, true, 0x30, "Stopped. 3 files were saved to F:\\x. Open them to check their content."),
        ];
        for (saved, failed, stopped, kind, text) in cases {
            assert_eq!(restored_summary(saved, "F:\\x", failed, stopped, Doubts::default()), text, "{saved} {failed} {stopped}");
            assert_eq!(restored_kind(saved, failed, stopped, Doubts::default()), kind, "{saved} {failed} {stopped}");
        }
    }

    #[test]
    fn the_summary_only_promises_the_reasons_it_shows() {
        let say = |saved, failed| restored_summary(saved, "F:\\x", failed, false, Doubts::default());
        assert!(say(3, 200).contains("200 could not be recovered (the log says why)"));
        assert!(say(3, 201).contains("201 could not be recovered (the log gives the reasons for the first 200)"));
        assert!(!say(0, 201).contains("Open"));
    }

    #[test]
    fn overwritten_unchecked_and_corrupt_files_are_never_reported_as_plain_success() {
        let say = |saved, overwritten, unchecked, corrupt| {
            let d = Doubts { overwritten, unchecked, corrupt };
            (restored_kind(saved, 0, false, d), restored_summary(saved, "F:\\x", 0, false, d))
        };
        let (kind, text) = say(3, 2, 0, 0);
        assert_eq!(kind, 0x30);
        assert!(text.contains("2 of them came from reused space and are probably not the original"), "{text}");
        let (kind, text) = say(2, 2, 0, 0);
        assert_eq!(kind, 0x10, "nothing intact is a failure");
        assert!(text.contains("None of them was recovered intact"), "{text}");
        let (kind, text) = say(3, 0, 2, 0);
        assert_eq!(kind, 0x30);
        assert!(text.contains("2 could not be checked"), "{text}");
        let (kind, text) = say(1, 0, 0, 1);
        assert_eq!(kind, 0x30);
        assert!(text.contains("1 file did not read back as written and was removed."), "{text}");
        assert_eq!(say(3, 0, 0, 0).0, 0x40);
    }

    #[test]
    fn one_file_is_counted_in_the_singular_everywhere() {
        assert_eq!([0, 1, 3].map(file_count), ["0 files", "1 file", "3 files"]);
        assert_eq!(found_summary(0, false), "No deleted files are still recorded on this volume.");
        assert_eq!(found_summary(0, true), "No deleted files were found in the parts of this volume that could be searched.");
        assert!(found_summary(1, false).starts_with("1 deleted file is still recorded. "));
        assert!(found_summary(1, true).starts_with("1 deleted file is still recorded. "));
        assert!(found_summary(3, false).starts_with("3 deleted files are still recorded. "));
        assert!(found_summary(3, true).starts_with("3 deleted files are still recorded. "));
        assert_eq!(count_line(0, 0, "E", false), "0 deleted files are still recorded on E:, 0 matches.");
        assert_eq!(count_line(0, 0, "E", true), "No deleted files found in the searched parts of E:.");
        assert_eq!(count_line(1, 1, "E", true), count_line(1, 1, "E", false));
        assert_eq!(count_line(1, 1, "E", false), "1 deleted file is still recorded on E:, 1 match.");
        assert_eq!(count_line(3, 1, "E", false), "3 deleted files are still recorded on E:, 1 match.");
        assert_eq!(count_line(3, 2, "E", false), "3 deleted files are still recorded on E:, 2 matches.");
        assert!(count_line(5000, 5000, "E", false).ends_with("5000 matches; the first 3000 are shown."));
        assert_eq!(recover_question(1, "1 KB", "E", "H"), "Recover 1 deleted file?\n\nUp to 1 KB from E: is copied to H:\\Dewako_Recovered. E: is only read.");
        for n in [0, 3] {
            assert!(recover_question(n, "1 KB", "E", "H").starts_with(&format!("Recover {n} deleted files?\n\n")));
            assert!(recover_question(n, "1 KB", "E", "H").contains("from E: are copied"));
        }
    }

    #[test]
    fn the_filter_looks_in_folders_and_names() {
        let files = [json!({"folder": "Users\\Ann\\Pictures", "name": "Beach.JPG", "size": 5}), json!({"folder": "Temp", "name": "x.tmp", "size": 2_000_000})];
        assert_eq!(matches(&files, "pictures\\beach"), [0]);
        assert_eq!(matches(&files, " .tmp "), [1]);
        assert_eq!(matches(&files, "").len(), 2);
        assert!(file_line(&files[0]).contains("1 KB"));
    }
}
