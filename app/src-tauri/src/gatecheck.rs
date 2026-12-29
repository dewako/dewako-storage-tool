//! Integration checks of the write gates, against real disk operations on **virtual disks**.
//! Built as a test binary and run step by step inside the recovery environment in a VM
//! (see `testing/gates/README.md`). Each step is one process:
//!
//! `GATE=<step> [GATE_DISK=<size in MB>] app_lib.exe gatecheck::step --exact --ignored --nocapture`
//!
//! A disk is chosen by its size, which every test disk has its own, and must report itself
//! as a virtual disk. Nothing here runs without `--ignored`.

use serde_json::Value;
use std::time::{Duration, Instant};

use crate::storage::{engine, planner::Op};

const MIB: u64 = 1 << 20;

fn env(name: &str) -> String {
    std::env::var(name).unwrap_or_default()
}

fn disks() -> Vec<Value> {
    {
        let l = crate::disks::layout();
        l.as_array().or_else(|| l["disks"].as_array()).cloned().unwrap_or_default()
    }
}

fn all_of_size() -> Vec<Value> {
    let mb: u64 = env("GATE_DISK").parse().expect("GATE_DISK: the disk's size in MB");
    let found: Vec<Value> = disks().into_iter().filter(|d| d["size"].as_u64() == Some(mb * MIB)).collect();
    for d in &found {
        crate::disks::require_disposable(d["number"].as_u64().unwrap());
    }
    found
}

/// The one disk of that size; with duplicates, the one `offline` picks.
fn disk() -> Value {
    let mut found = all_of_size();
    if found.len() > 1 {
        found.retain(|d| d["offline"] == true);
    }
    assert_eq!(found.len(), 1, "exactly one test disk of this size");
    found.remove(0)
}

fn number(d: &Value) -> u32 {
    d["number"].as_u64().unwrap() as u32
}

fn hash(n: u32) -> String {
    let script = std::path::Path::new(&env("GATE_HOME")).join("hash-disk.ps1");
    let out = std::process::Command::new("powershell")
        .args(["-NoProfile", "-ExecutionPolicy", "Bypass", "-File"])
        .arg(script)
        .args(["-DiskNumber", &n.to_string(), "-FirstMB", "4096"])
        .output()
        .expect("powershell");
    let text = String::from_utf8_lossy(&out.stdout);
    text.lines()
        .find_map(|l| l.strip_prefix("SHA256 "))
        .and_then(|l| l.split_whitespace().next())
        .unwrap_or_else(|| panic!("no hash: {text} {}", String::from_utf8_lossy(&out.stderr)))
        .to_string()
}

fn show(d: &Value) {
    let parts: Vec<String> = d["partitions"].as_array().into_iter().flatten()
        .map(|p| format!("{}:{}MB {} {}", p["letter"].as_str().unwrap_or(""), p["size"].as_u64().unwrap_or(0) / MIB, p["fs"].as_str().unwrap_or(""), p["label"].as_str().unwrap_or("")))
        .collect();
    println!("disk {} {}MB offline={} readonly={} duplicate_of={} device={} parts={parts:?}", d["number"], d["size"].as_u64().unwrap_or(0) / MIB,
        d["offline"], d["readonly"], d["duplicate_of"], d["instance"].as_str().unwrap_or("").split('_').next().unwrap_or(""));
}

/// The call must be refused by the allowance gate and leave every byte of the disk as it was.
fn refused(n: u32, what: &str, call: impl FnOnce() -> Result<String, String>) {
    let before = hash(n);
    let result = call();
    std::thread::sleep(Duration::from_secs(3));
    let after = hash(n);
    println!("{what}: {result:?}");
    println!("  before {before}\n  after  {after}\n  identical={}", before == after);
    let why = result.expect_err("must be refused");
    assert!(why.contains("write-protected") || why.contains("read-only") || why.contains("Allow writing to it first"), "refused for another reason: {why}");
    assert_eq!(before, after, "a refused operation changed the disk");
}

fn open_record() -> engine::Open {
    let mut open = engine::open_operations();
    assert_eq!(open.len(), 1, "one open operation: {:?}", open.iter().map(|o| &o.record.summary).collect::<Vec<_>>());
    open.remove(0)
}

fn wait_for_plan() -> engine::Status {
    let started = Instant::now();
    loop {
        let s = engine::plan_status().expect("a plan status");
        if !s.running {
            return s;
        }
        assert!(started.elapsed().as_secs() < 900, "the plan did not finish");
        std::thread::sleep(Duration::from_millis(200));
    }
}

/// Runs this binary again for `step`, and kills it as soon as `reached` says so.
fn kill_when(step: &str, mut reached: impl FnMut() -> bool) {
    let mut child = std::process::Command::new(std::env::current_exe().unwrap())
        .args(["gatecheck::step", "--exact", "--ignored", "--nocapture"])
        .env("GATE", step)
        .spawn()
        .expect("child");
    let started = Instant::now();
    loop {
        if reached() {
            child.kill().unwrap();
            child.wait().unwrap();
            println!("killed {step} after {:?}", started.elapsed());
            return;
        }
        if let Some(status) = child.try_wait().unwrap() {
            panic!("{step} ended ({status}) before it could be interrupted");
        }
        assert!(started.elapsed().as_secs() < 300, "{step} never got there");
        std::thread::sleep(Duration::from_millis(1));
    }
}

fn first_data_partition(d: &Value) -> Value {
    d["partitions"].as_array().unwrap().iter()
        .find(|p| crate::partition::ordinary(p["type"].as_str().unwrap_or("")))
        .expect("a data partition")
        .clone()
}

/// The request the Partitions page sends; `extra` adds the fields of the action.
fn partition_request(d: &Value, action: &str, extra: Value) -> crate::partition::Request {
    let mut r = serde_json::json!({ "action": action, "disk": number(d), "id": d["id"], "confirm": "yes" });
    r.as_object_mut().unwrap().extend(extra.as_object().cloned().unwrap_or_default());
    serde_json::from_value(r).unwrap()
}

fn move_op() -> (u64, u64) {
    // The test volume starts at 500 MB and is moved down to 100 MB, over its own old place.
    (500 * MIB, 100 * MIB)
}

// ---- Replacement tests: clone, restore, partition changes and file destinations ----

fn of_size(mb: u64) -> Value {
    let found = disks().into_iter().find(|d| d["size"].as_u64() == Some(mb * MIB)).unwrap_or_else(|| panic!("no {mb} MB disk"));
    crate::disks::require_disposable(found["number"].as_u64().unwrap());
    found
}

/// The source disk of clones and backups.
const SOURCE_MB: u64 = 300;

fn archive() -> String {
    format!(r"{}\source.dsb", env("DEWAKO_DATA_DIR").trim_end_matches('\\'))
}

fn wait_clone() -> Result<String, String> {
    let started = Instant::now();
    loop {
        let s = serde_json::to_value(crate::clone::clone_status()).unwrap();
        if s["running"] == false {
            let message = s["message"].as_str().unwrap_or("").to_string();
            return if message.starts_with("Finished.") { Ok(message) } else { Err(message) };
        }
        assert!(started.elapsed().as_secs() < 900);
        std::thread::sleep(Duration::from_millis(300));
    }
}

fn wait_job() -> Result<String, String> {
    let started = Instant::now();
    loop {
        let j = serde_json::to_value(crate::backup::engine::backup_job()).unwrap();
        if j["running"] == false {
            return match j["error"].as_str() {
                Some(e) => Err(e.to_string()),
                None => Ok("Done".into()),
            };
        }
        assert!(started.elapsed().as_secs() < 900);
        std::thread::sleep(Duration::from_millis(300));
    }
}

fn backup(destination: String, method: &str) -> Result<String, String> {
    let source = of_size(SOURCE_MB);
    let request = serde_json::json!({
        "kind": "disk",
        "source": { "disk": source["number"], "disk_id": source["id"], "whole_disk": true, "method": method, "raw_allowed": true, "live": "offline" },
        "destination": destination, "split_mb": 0, "description": "gate", "tags": [],
        "compression": crate::backup::codec::Compression::RECOMMENDED,
        "perf_mode": "auto", "perf": null, "on_error": "stop", "verify": "chunks", "restore_test": false,
    });
    crate::backup::engine::backup_start(serde_json::from_value(request).unwrap())?;
    wait_job()
}

/// One operation against the disk `target`, built from the layout as the screen would
/// build it, and run through the backend the screens call.
fn operation(name: &str, target: &Value) -> Result<String, String> {
    let n = number(target);
    let id = target["id"].as_str().unwrap().to_string();
    let part = || first_data_partition(target);
    let letter = || part()["letter"].as_str().unwrap().trim_end_matches(':').to_string();
    let change = |action: &str, extra: Value| crate::partition::apply_partition(partition_request(target, action, extra)).map(|_| "Done".to_string());
    let on_part = |action: &str, more: Value| {
        let p = part();
        let mut extra = serde_json::json!({ "partition": p["number"], "offset": p["offset"] });
        extra.as_object_mut().unwrap().extend(more.as_object().cloned().unwrap_or_default());
        change(action, extra)
    };
    match name {
        // A Smart clone that also converts the partition table, so volumes get unhidden.
        "clone-convert" => {
            crate::clone::start_clone(number(&of_size(SOURCE_MB)), n, id, "ERASE".into(), true, false, Some("smart".into()), Some("mbr".into()), None, None)?;
            wait_clone()
        }
        "clone-overlapped" | "clone-threads" => {
            let io = if name == "clone-threads" { "threads" } else { "overlapped" };
            crate::clone::start_clone(number(&of_size(SOURCE_MB)), n, id, "ERASE".into(), true, false, Some("exact".into()), None, None, Some(io.into()))?;
            wait_clone()
        }
        "clone" | "clone-reopen" => {
            let io = (name == "clone-reopen").then(|| "overlapped".to_string());
            crate::clone::start_clone(number(&of_size(SOURCE_MB)), n, id, "ERASE".into(), true, false, Some("exact".into()), None, None, io)?;
            wait_clone()
        }
        "part-clone" => {
            let source = of_size(SOURCE_MB);
            let (from, to) = (first_data_partition(&source), part());
            let request = serde_json::json!({
                "source": source["number"], "source_partition": from["number"], "source_offset": from["offset"],
                "target": n, "target_id": id, "target_partition": to["number"], "target_offset": to["offset"],
                "confirm": "erase", "verify": false, "mode": "exact",
            });
            crate::clone::start_partition_clone(serde_json::from_value(request).unwrap())?;
            wait_clone()
        }
        "restore" | "restore-part" => {
            let whole = name == "restore";
            let scope = if whole {
                serde_json::json!({ "scope": "disk", "new_identity": true })
            } else {
                let to = part();
                serde_json::json!({ "scope": "partitions", "map": [{ "part": 1, "dest_offset": to["offset"], "dest_length": to["size"] }] })
            };
            let request = serde_json::json!({ "archive": archive(), "scope": scope, "target": n, "target_id": id, "verify": false });
            let phrase = format!("{} DISK {n}", if whole { "ERASE" } else { "OVERWRITE" });
            crate::backup::engine::restore_start(serde_json::from_value(request).unwrap(), phrase)?;
            wait_job()
        }
        "create" => {
            let free = target["free"].as_array().unwrap().iter().max_by_key(|r| r["size"].as_u64()).unwrap().clone();
            change("create", serde_json::json!({ "offset": free["offset"], "size_mb": 100, "fs": "NTFS", "label": "NEW" }))
        }
        "delete" => on_part("delete", serde_json::json!({})),
        "format" => on_part("format", serde_json::json!({ "fs": "NTFS", "label": "AGAIN" })),
        "grow" => on_part("resize", serde_json::json!({ "size_mb": 450 })),
        "shrink" => on_part("resize", serde_json::json!({ "size_mb": 200 })),
        "split" => on_part("split", serde_json::json!({ "size_mb": 100, "fs": "NTFS", "label": "SPLIT" })),
        "label" => on_part("label", serde_json::json!({ "label": "RENAMED" })),
        "repair" => crate::partition::check_volume(&letter(), true),
        "backup-destination" => backup(format!(r"{}:\backup.dsb", letter()), "used"),
        "undelete-destination" => crate::recovery::destination(number(&of_size(SOURCE_MB)), &format!(r"{}:\", letter())).map(|_| "Destination accepted".into()),
        other => panic!("unknown operation {other}"),
    }
}

/// `GATE_ACTION` names the operation, `GATE_DISK` the target's size. `GATE_EXPECT`:
/// "run" (must succeed), "refused" (must fail at the gate, target byte-identical), or
/// "observe" (only report, for showing what the code did before the gate).
fn replacement_step() {
    let (action, expect) = (env("GATE_ACTION"), env("GATE_EXPECT"));
    let target = of_size(env("GATE_DISK").parse().unwrap());
    let n = number(&target);
    show(&target);
    let before = hash(n);
    if env("GATE_UNPROTECT_ARRIVAL") == "1" {
        // SAFETY: the step is the only test running in this process.
        unsafe { std::env::set_var("GATE_UNPROTECT", n.to_string()) };
    }
    let result = operation(&action, &target);
    std::thread::sleep(Duration::from_secs(4));
    let after = hash(of_size(env("GATE_DISK").parse().unwrap())["number"].as_u64().unwrap() as u32);
    println!("{action} [{expect}]: {result:?}");
    println!("  before {before}\n  after  {after}\n  identical={}", before == after);
    all_of_size().iter().for_each(show);
    match expect.as_str() {
        "refused" => {
            let why = result.expect_err("must be refused");
            // "repair" is refused outright in the recovery environment, allowed or not.
            assert!(["write-protected", "read-only", "removed or replaced", "medium in the drive changed", "not done in the recovery environment"].iter().any(|w| why.contains(w)), "refused for another reason: {why}");
            assert_eq!(before, after, "a refused operation changed the disk");
        }
        "run" => {
            result.expect("an authorized operation must succeed");
        }
        "observe" => {}
        other => panic!("unknown GATE_EXPECT {other}"),
    }
}

/// Interrupted backups only: restores leave records of their own.
fn backups() -> Vec<Value> {
    crate::backup::engine::backup_interrupted().into_iter().filter(|j| j["kind"] == "backup").collect()
}

#[test]
#[ignore]
fn step() {
    let step = env("GATE");
    println!("=== {step} disk {} MB, recovery environment: {}", env("GATE_DISK"), crate::environment::is_winpe());
    match step.as_str() {
        "mount" => {
            println!("problems: {:?}", crate::disks::mount_read_only());
            std::thread::sleep(Duration::from_secs(3));
            disks().iter().for_each(show);
        }
        "list" => disks().iter().for_each(show),
        // Before real_offline_copy: the copy of a disk must have arrived offline, as a duplicate of its
        // original. Says so, or fails saying why; then allows writing to the copy only, as the Allow
        // writing button does (a duplicate stays offline), and records the two numbers for the test.
        "offline-prep" => {
            let found: Vec<Value> = all_of_size();
            found.iter().for_each(show);
            // Both disks of the pair report each other; the one kept offline is the copy.
            let copy: Vec<&Value> = found.iter().filter(|d| !d["duplicate_of"].is_null() && d["offline"] == true).collect();
            assert_eq!(copy.len(), 1, "PRECONDITION NOT MET: expected exactly one offline disk reported as a duplicate of another");
            let (c, o) = (number(copy[0]), copy[0]["duplicate_of"].as_u64().unwrap() as u32);
            println!("PRECONDITION copy=disk {c} duplicate_of={o} offline={} readonly={} ; original=disk {o} offline={}", copy[0]["offline"], copy[0]["readonly"],
                found.iter().find(|d| number(d) == o).map(|d| d["offline"].to_string()).unwrap_or_default());
            assert_eq!(copy[0]["offline"], true, "PRECONDITION NOT MET: the copy arrived online, so the test cannot start");
            let result = crate::disks::allow_writing(c, copy[0]["instance"].as_str().unwrap_or(""));
            println!("allow_writing(copy): {result:?}");
            std::thread::sleep(Duration::from_secs(3));
            disks().iter().for_each(show);
            let after = disks().into_iter().find(|d| number(d) == c).expect("the copy");
            assert_eq!(after["offline"], true, "allowing writing must leave the duplicate offline");
            std::fs::write(r"x:\gr\nums.cmd", format!("set P={c}\r\nset T={o}\r\n")).expect("write the numbers");
        }
        // What Windows answers for every disk, query by query.
        "probe" => crate::disks::probe(),
        "hash" => println!("hash {}", hash(number(&disk()))),
        "allow" => {
            let d = disk();
            let result = crate::disks::allow_writing(number(&d), d["instance"].as_str().unwrap_or(""));
            println!("allow_writing: {result:?}");
            std::thread::sleep(Duration::from_secs(3));
            all_of_size().iter().for_each(show);
        }
        // Gate 1: "Bring the disk online".
        "online-refused" => {
            let d = disk();
            assert_eq!(d["offline"], true, "needs an offline disk");
            let (n, id) = (number(&d), d["windows_id"].as_str().unwrap().to_string());
            refused(n, "native::bring_online, same ID", || crate::native::bring_online(n, &id, false).map(|_| "online".into()));
            refused(n, "native::bring_online, new ID", || crate::native::bring_online(n, &id, true).map(|_| "online".into()));
            refused(n, "Partitions page: online", || crate::partition::apply_partition(partition_request(&d, "online", Value::Null)).map(|_| "online".into()));
            let d = disk();
            println!("still offline={}", d["offline"]);
            assert_eq!(d["offline"], true);
        }
        "online" => {
            let d = disk();
            let n = number(&d);
            let before = hash(n);
            let result = crate::partition::apply_partition(partition_request(&d, "online", Value::Null));
            std::thread::sleep(Duration::from_secs(3));
            println!("Partitions page: online: {result:?}");
            println!("  before {before}\n  after  {}", hash(n));
            all_of_size().iter().for_each(show);
            result.expect("brought online");
        }
        // Gate 2: the interrupted-operation actions.
        "move-child" => {
            let d = disk();
            let (from, to) = move_op();
            let base = engine::analyze_disk(number(&d)).unwrap().vdisk;
            engine::plan_execute(number(&d), base.id, vec![Op::Move { key: format!("p{from}"), offset: to }], "yes".into()).unwrap();
            let s = wait_for_plan();
            println!("child finished: {:?}", s.error);
            assert!(s.finished, "the move failed");
        }
        "format-child" => {
            let d = disk();
            let p = first_data_partition(&d);
            let base = engine::analyze_disk(number(&d)).unwrap().vdisk;
            let key = format!("p{}", p["offset"].as_u64().unwrap());
            engine::plan_execute(number(&d), base.id, vec![Op::Format { key, fs: "NTFS".into(), label: "AGAIN".into() }], "yes".into()).unwrap();
            let s = wait_for_plan();
            println!("child finished: {:?}", s.error);
        }
        "make-move" => {
            kill_when("move-child", || {
                crate::storage::opjournal::load_all().into_iter()
                    .any(|r| r.stage == "copying" && r.moved.is_some_and(|m| m.done() >= 64 * MIB))
            });
            let o = open_record();
            println!("interrupted: {} -> {} {:?}", o.record.summary, o.assessment.decision, o.assessment.actions);
        }
        "make-format" => {
            let d = disk();
            let n = number(&d);
            let offset = first_data_partition(&d)["offset"].as_u64().unwrap();
            let handle = crate::native::open_layout(n).unwrap();
            kill_when("format-child", || {
                let Ok(layout) = crate::native::read_layout(&handle) else { return false };
                let count = crate::native::le32(&layout, 4) as usize;
                !(0..count).any(|i| {
                    let e = &layout[crate::native::HEAD + crate::native::ENTRY * i..];
                    crate::native::le64(e, 8) == offset && crate::native::le64(e, 16) > 0
                })
            });
            let o = open_record();
            println!("interrupted: {} -> {} {:?}", o.record.summary, o.assessment.decision, o.assessment.actions);
        }
        "recover-refused" => {
            let n = number(&disk());
            let o = open_record();
            let action = env("GATE_ACTION");
            println!("record: {} -> {} {:?}", o.record.summary, o.assessment.decision, o.assessment.actions);
            assert!(o.assessment.actions.iter().any(|a| *a == action), "{action} is not offered");
            refused(n, &format!("operation_recover {action}"), || engine::operation_recover(o.record.id.clone(), action.clone()));
            assert_eq!(engine::open_operations().len(), 1, "the record stays open");
        }
        "recover" => {
            let n = number(&disk());
            let o = open_record();
            let action = env("GATE_ACTION");
            let before = hash(n);
            let result = engine::operation_recover(o.record.id.clone(), action.clone());
            println!("operation_recover {action}: {result:?}");
            result.expect("accepted");
            if action == "resume" {
                let s = wait_for_plan();
                s.log.iter().for_each(|l| println!("    {l}"));
                assert!(s.finished, "{:?}", s.error);
            }
            std::thread::sleep(Duration::from_secs(5));
            let after = hash(n);
            println!("  before {before}\n  after  {after}\n  identical={}", before == after);
            println!("open records: {}", engine::open_operations().len());
            all_of_size().iter().for_each(show);
        }
        // Verify and dismiss only read the disk; they must work without an allowance.
        "reads-only" => {
            let n = number(&disk());
            let o = open_record();
            let action = env("GATE_ACTION");
            println!("record: {} -> {} {:?}", o.record.summary, o.assessment.decision, o.assessment.actions);
            let before = hash(n);
            let result = engine::operation_recover(o.record.id.clone(), action.clone());
            std::thread::sleep(Duration::from_secs(3));
            let after = hash(n);
            println!("operation_recover {action}: {result:?}\n  before {before}\n  after  {after}\n  identical={}", before == after);
            result.expect("accepted");
            assert_eq!(before, after);
            assert_eq!(engine::open_operations().len(), 0);
        }
        // Puts a finished record back to "interrupted after the table was written", so that
        // Verify is offered for it. The record is edited; the disk is not touched.
        "reopen" => {
            let mut r = crate::storage::opjournal::load_all().into_iter().max_by_key(|r| r.updated).expect("a record");
            r.state = "failed".into();
            r.verification = String::new();
            r.stage = "table-written".into();
            crate::storage::opjournal::save(&mut r).unwrap();
            let o = open_record();
            println!("reopened: {} -> {} {:?}", o.record.summary, o.assessment.decision, o.assessment.actions);
        }
        // Gate 3: exFAT rollback.
        "exfat-child" => {
            let d = disk();
            let p = first_data_partition(&d);
            let r = partition_request(&d, "resize", serde_json::json!({ "partition": p["number"], "offset": p["offset"], "size_mb": 1100 }));
            println!("child finished: {:?}", crate::partition::apply_partition(r));
        }
        "make-exfat" => {
            // Interrupted only once the volume's boot sector really is different, so that
            // a rollback has something to put back.
            let d = disk();
            let offset = first_data_partition(&d)["offset"].as_u64().unwrap();
            let handle = crate::native::open_layout(number(&d)).unwrap();
            let boot = || {
                let mut sector = vec![0u8; 8192];
                let start = (sector.as_ptr() as usize).wrapping_neg() % 4096;
                std::os::windows::fs::FileExt::seek_read(&handle, &mut sector[start..start + 4096], offset).ok()?;
                Some(sector[start..start + 4096].to_vec())
            };
            let first = boot().expect("the boot sector");
            let folder = crate::exfatresize::undo_dir().unwrap();
            kill_when("exfat-child", || {
                std::fs::read_dir(&folder).into_iter().flatten().flatten().any(|e| e.path().extension().is_some_and(|x| x == "undo"))
                    && boot().is_some_and(|now| now != first)
            });
            for u in crate::exfatresize::pending() {
                println!("pending: {} ({} ranges)", u.what, u.ranges.len());
            }
            assert_eq!(crate::exfatresize::pending().len(), 1, "an undo record was left");
        }
        "rollback-refused" => {
            let n = number(&disk());
            let u = crate::exfatresize::pending().into_iter().next().expect("a pending record");
            refused(n, "exfat_rollback", || crate::native::exfat_rollback(&u.id));
            assert_eq!(crate::exfatresize::pending().len(), 1, "the undo record is kept");
        }
        "rollback" => {
            let n = number(&disk());
            let u = crate::exfatresize::pending().into_iter().next().expect("a pending record");
            let before = hash(n);
            let result = crate::native::exfat_rollback(&u.id);
            std::thread::sleep(Duration::from_secs(5));
            println!("exfat_rollback: {result:?}\n  before {before}\n  after  {}", hash(n));
            result.expect("rolled back");
            assert_eq!(crate::exfatresize::pending().len(), 0);
            all_of_size().iter().for_each(show);
        }
        // Every file the preparation wrote, against its manifest "<sha>  <relative path>".
        "files" => {
            let mut d = disk();
            // A fresh clone or restore has no drive letter yet.
            if first_data_partition(&d)["letter"] == "" {
                let p = first_data_partition(&d);
                let request = partition_request(&d, "letter", serde_json::json!({ "partition": p["number"], "offset": p["offset"], "letter": "R" }));
                crate::partition::apply_partition(request).expect("a drive letter");
                std::thread::sleep(Duration::from_secs(3));
                d = disk();
            }
            let p = first_data_partition(&d);
            let letter = p["letter"].as_str().unwrap().trim_end_matches(':').to_string();
            let script = format!(
                "$bad=0;$n=0; Get-Content '{letter}:\\manifest.txt' | ForEach-Object {{ $h,$f = $_ -split '  ',2; $n++; if ((Get-FileHash -LiteralPath ('{letter}:\\'+$f)).Hash -ne $h) {{ $bad++ }} }}; \"files=$n bad=$bad\"; chkdsk {letter}: | Select-Object -Last 14; \"chkdsk exit $LASTEXITCODE\""
            );
            let out = std::process::Command::new("powershell").args(["-NoProfile", "-ExecutionPolicy", "Bypass", "-Command", &script]).output().unwrap();
            let text = String::from_utf8_lossy(&out.stdout);
            println!("{text}{}", String::from_utf8_lossy(&out.stderr));
            assert!(text.contains(" bad=0") && text.contains("chkdsk exit 0"), "files or file system damaged");
        }
        // An exact clone keeps the source's disk ID: the target must be left offline, and
        // the source must not change. GATE_ACTION is the target's size in MB.
        // A long write to a file on an allowed disk stops soon after the disk stops being
        // allowed, as a replaced disk looks to the check. GATE_ACTION is a folder on it.
        "dest-watch" => {
            use std::io::Write;
            let target = disk();
            crate::disks::require_disposable(number(&target).into());
            let mut folder = env("GATE_ACTION");
            if folder == "auto" {
                let letter = target["partitions"].as_array().into_iter().flatten().filter_map(|p| p["letter"].as_str()).find(|l| !l.is_empty()).expect("a lettered partition").to_string();
                folder = format!("{}:\\", letter.trim_end_matches(['\\', ':']));
            }
            crate::disks::authorize_path(&folder).expect("the disk must be allowed first");
            let path = std::path::Path::new(&folder).join("dewako-watch.tmp");
            let file = std::fs::OpenOptions::new().write(true).create_new(true).open(&path).expect("create");
            let mut out = crate::disks::Watched { inner: file, watch: crate::disks::DestinationWatch::with(&folder, Duration::from_millis(500), crate::disks::authorize_path) };
            let chunk = vec![7u8; 1 << 20];
            let (started, mut revoked, mut written) = (Instant::now(), None::<Instant>, 0u64);
            let outcome = loop {
                if revoked.is_none() && started.elapsed() > Duration::from_secs(2) {
                    crate::protect::revoke_all();
                    revoked = Some(Instant::now());
                }
                if let Err(e) = out.write_all(&chunk) {
                    break e.to_string();
                }
                written += 1;
                if started.elapsed() > Duration::from_secs(20) {
                    break "never stopped".to_string();
                }
                std::thread::sleep(Duration::from_millis(100));
            };
            let after = revoked.map(|r| r.elapsed().as_secs_f64()).unwrap_or(-1.0);
            println!("dest-watch: wrote {written} MB, stopped {after:.1} s after the allowance was removed: {outcome}");
            assert!(revoked.is_some() && outcome.contains("write-protected") && after < 3.0, "the write did not stop in time");
        }
        "clone-same-id" => {
            let source = disk();
            let mb: u64 = env("GATE_ACTION").parse().unwrap();
            let target = disks().into_iter().find(|d| d["size"].as_u64() == Some(mb * MIB)).expect("the target");
            crate::disks::require_disposable(target["number"].as_u64().unwrap());
            let before = hash(number(&source));
            crate::clone::start_clone(number(&source), number(&target), target["id"].as_str().unwrap().into(), "ERASE".into(), false, true, Some("exact".into()), None, None, None).unwrap();
            let started = Instant::now();
            let done = loop {
                let s = serde_json::to_value(crate::clone::clone_status()).unwrap();
                if s["running"] == false {
                    break s;
                }
                assert!(started.elapsed().as_secs() < 900);
                std::thread::sleep(Duration::from_millis(300));
            };
            println!("clone: {}", done["message"]);
            std::thread::sleep(Duration::from_secs(5));
            disks().iter().for_each(show);
            let after = hash(number(&source));
            println!("source before {before}\n       after  {after}\n  identical={}", before == after);
            assert_eq!(before, after, "the source changed");
            let target = disks().into_iter().find(|d| d["size"].as_u64() == Some(mb * MIB)).expect("the target is listed");
            assert_eq!(target["offline"], true, "a writable copy with the source's ID came online");
        }
        "op" => replacement_step(),
        // An interrupted backup onto the disk of size GATE_DISK, to try to continue.
        "backup-child" => println!("backup: {:?}", backup(format!(r"{}:\partial.dsb", first_data_partition(&disk())["letter"].as_str().unwrap()), "every")),
        "make-partial" => {
            kill_when("backup-child", || !backups().is_empty());
            println!("interrupted: {:?}", backups().iter().map(|j| j["id"].clone()).collect::<Vec<_>>());
        }
        "resume-backup" => {
            let id = backups()[0]["id"].as_str().unwrap().to_string();
            crate::backup::engine::backup_resume(id, None).expect("continued");
            wait_job().expect("the backup finished");
        }
        "resume-backup-refused" => {
            let n = number(&disk());
            let id = backups()[0]["id"].as_str().unwrap().to_string();
            refused(n, "backup_resume", || crate::backup::engine::backup_resume(id.clone(), None));
        }
        // What Windows does to a virtual disk the app attaches, moment by moment.
        "vhd-probe" => {
            use std::os::windows::fs::FileExt;
            let folder = std::path::PathBuf::from(env("GATE_ACTION"));
            let mut td = crate::backup::vhd::TempDisk::create(&folder, 64 * MIB, 512).expect("a temporary disk");
            let started = Instant::now();
            let physical = td.vhd.as_mut().unwrap().attach(false, false).expect("attach");
            let n = td.vhd.as_ref().unwrap().number().unwrap();
            let device = crate::backup::vhd::open_rw(&physical).expect("open");
            let sector = vec![0u8; 8192];
            let at = (sector.as_ptr() as usize).wrapping_neg() % 4096;
            let mut last = String::new();
            while started.elapsed() < Duration::from_secs(8) {
                let write = device.file.seek_write(&sector[at..at + 4096], 0).map(|_| "ok".to_string()).unwrap_or_else(|e| e.raw_os_error().unwrap_or(0).to_string());
                let state = format!("attributes={:?} write={write}", crate::disks::attributes(n));
                if state != last {
                    println!("{:>5} ms  {state}", started.elapsed().as_millis());
                    last = state;
                }
                std::thread::sleep(Duration::from_millis(5));
            }
        }
        "backup" => println!("backup: {:?}", backup(archive(), "used").expect("the archive for the restore tests")),
        other => panic!("unknown step {other}"),
    }
    println!("=== {step} PASSED");
}
