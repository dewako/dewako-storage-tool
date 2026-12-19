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
        assert!(d["model"].as_str().unwrap_or("").contains("Virtual Disk"), "refusing: {} is not a virtual disk", d["model"]);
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
            let d = disk();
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
        "clone-same-id" => {
            let source = disk();
            let mb: u64 = env("GATE_ACTION").parse().unwrap();
            let target = disks().into_iter().find(|d| d["size"].as_u64() == Some(mb * MIB)).expect("the target");
            assert!(target["model"].as_str().unwrap_or("").contains("Virtual Disk"));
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
        other => panic!("unknown step {other}"),
    }
    println!("=== {step} PASSED");
}
