//! `dsb`: the Dewako Secure Backup console tool, for the recovery environment (WinPE)
//! and for scripts. It drives the same engine as the app's Backup, Archives and
//! Restore screens, with the same checks and the same typed confirmations. Nothing is
//! scheduled; every command runs once, when typed.
//!
//!   dsb disks
//!   dsb info    <archive>
//!   dsb verify  <archive> [--chunks]
//!   dsb restore <archive> --disk N [--keep-id] [--no-verify] [--letters]
//!   dsb test    <archive> --folder <folder>
//!   dsb backup  --disk N --to <file.dsb> [--parts OFFSET,...] [--every-sector]
//!               [--encrypt] [--split MB] [--zstd LEVEL | --lz4 | --store] [--force-dismount]
//!   dsb resume  [ID]
use app_lib::backup::codec::{Algorithm, Compression};
use app_lib::backup::engine::{self, BackupRequest, RestoreRequest, SourceRequest};
use app_lib::backup::restore::Scope;
use serde_json::Value;
use std::io::Write;
use std::time::Duration;

fn usage() -> ! {
    eprintln!(
        "Dewako Secure Backup console tool\n\n\
         dsb disks\n\
         dsb allow-writing N     (recovery environment: disks start write-protected)\n\
         dsb info    <archive>\n\
         dsb verify  <archive> [--chunks]      (a restore needs a passed --chunks check)\n\
         dsb restore <archive> --disk N [--keep-id] [--no-verify] [--letters]\n\
         dsb test    <archive> --folder <folder>\n\
         dsb salvage <archive> --to <folder>   (unverified data, written as files; never to a disk)\n\
         dsb backup  --disk N --to <file.dsb> [--parts OFFSET,...] [--every-sector]\n\
         \x20           [--encrypt] [--split MB] [--zstd LEVEL | --lz4 | --store] [--force-dismount]\n\
         dsb resume  [ID]\n"
    );
    std::process::exit(2)
}

fn fail(e: impl std::fmt::Display) -> ! {
    eprintln!("Error: {e}");
    std::process::exit(1)
}

fn flag(args: &[String], name: &str) -> bool {
    args.iter().any(|a| a == name)
}

fn value(args: &[String], name: &str) -> Option<String> {
    args.iter().position(|a| a == name).and_then(|i| args.get(i + 1)).cloned()
}

/// Reads a line from the console without showing it.
fn secret(prompt: &str) -> String {
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn GetStdHandle(n: u32) -> isize;
        fn GetConsoleMode(h: isize, m: *mut u32) -> i32;
        fn SetConsoleMode(h: isize, m: u32) -> i32;
    }
    print!("{prompt}");
    let _ = std::io::stdout().flush();
    // SAFETY: the standard input handle and a mode word.
    let h = unsafe { GetStdHandle(-10i32 as u32) };
    let mut mode = 0u32;
    let console = unsafe { GetConsoleMode(h, &mut mode) } != 0;
    if console {
        unsafe { SetConsoleMode(h, mode & !0x4) }; // no ENABLE_ECHO_INPUT
    }
    let mut line = String::new();
    let _ = std::io::stdin().read_line(&mut line);
    if console {
        unsafe { SetConsoleMode(h, mode) };
        println!();
    }
    line.trim_end_matches(['\r', '\n']).to_string()
}

fn ask(prompt: &str) -> String {
    print!("{prompt}");
    let _ = std::io::stdout().flush();
    let mut line = String::new();
    let _ = std::io::stdin().read_line(&mut line);
    line.trim().to_string()
}

fn mb(b: u64) -> String {
    format!("{} MB", b / 1_000_000)
}

/// Waits for the running job, printing its stages and progress.
fn wait() -> Value {
    let mut last_log = 0;
    loop {
        let Some(j) = engine::backup_job() else { fail("No job is running.") };
        for l in &j.log[last_log.min(j.log.len())..] {
            println!("\r  {l}                              ");
        }
        last_log = j.log.len();
        if j.running {
            if j.total > 0 {
                print!("\r  {}: {:5.1}%  {}/s     ", j.stage, j.done as f64 * 100.0 / j.total as f64, mb(j.rate as u64));
            } else if j.done > 0 {
                print!("\r  {}: {}     ", j.stage, mb(j.done));
            }
            let _ = std::io::stdout().flush();
            std::thread::sleep(Duration::from_millis(500));
            continue;
        }
        println!();
        if let Some(e) = j.error {
            fail(e);
        }
        return j.result.unwrap_or(Value::Null);
    }
}

/// Unlocks an encrypted archive for this run (password, or the recovery key).
fn unlock(path: &str) {
    let i = engine::archive_open(path.into()).unwrap_or_else(|e| fail(e));
    if !i.encrypted {
        return;
    }
    for _ in 0..3 {
        let pw = secret("Archive password (leave empty to use the recovery key): ");
        let r = if pw.is_empty() {
            engine::archive_unlock(path.into(), ask("Recovery key: "), "recovery".into())
        } else {
            engine::archive_unlock(path.into(), pw, "password".into())
        };
        match r {
            Ok(_) => return,
            Err(e) => eprintln!("  {e}"),
        }
    }
    fail("Not unlocked.")
}

fn disks() {
    let d = engine::backup_disks();
    for x in d.as_array().into_iter().flatten() {
        println!(
            "Disk {}  {}  {}  {}  {}-byte sectors{}{}",
            x["number"],
            x["model"].as_str().unwrap_or(""),
            mb(x["size"].as_u64().unwrap_or(0)),
            app_lib::environment::style_text(
                x["style"].as_str().unwrap_or(""),
                x["id"].as_str().unwrap_or(""),
                x["partitions"].as_array().map_or(0, |p| p.len())
            ),
            x["sector"],
            if x["system"] == true { "  [Windows/boot]" } else { "" },
            if x["readonly"] == true { "  [read-only]" } else { "" }
        );
        for p in x["partitions"].as_array().into_iter().flatten() {
            println!(
                "    {:>3}  at {:>10} MB  {:>10}  {:<6} {:<3} {}",
                p["number"],
                p["offset"].as_u64().unwrap_or(0) >> 20,
                mb(p["size"].as_u64().unwrap_or(0)),
                p["fs"].as_str().unwrap_or(""),
                p["letter"].as_str().map(|l| if l.is_empty() { String::new() } else { format!("{l}:") }).unwrap_or_default(),
                p["label"].as_str().unwrap_or("")
            );
        }
    }
}

fn info(path: &str) {
    let mut i = engine::archive_open(path.into()).unwrap_or_else(|e| fail(e));
    if i.encrypted && !i.unlocked {
        println!("The archive is encrypted.");
        unlock(path);
        i = engine::archive_open(path.into()).unwrap_or_else(|e| fail(e));
    }
    println!("Archive   {}", i.path);
    println!("Format    DSB {}  id {}", i.version, i.archive_id);
    println!("State     {:?}{}", i.completeness, if i.missing_parts.is_empty() { String::new() } else { format!(" (missing parts {:?})", i.missing_parts) });
    println!("Parts     {} file(s), {}", i.parts.len(), mb(i.size));
    println!("Encrypted {}", if i.encrypted { format!("yes ({})", i.key_slots.join(", ")) } else { "NO".into() });
    if let Some(m) = &i.manifest {
        println!("Kind      {}  {}", m.kind, m.description);
        println!("Source    {} {} ({}-byte sectors, {})", m.source.model, mb(m.source.size), m.source.logical_sector, m.source.style);
        for p in &m.partitions {
            println!("  {:>3}  at {:>8} MB  {:>10}  {:<7} {:?}  {}", p.number, p.offset >> 20, mb(p.length), p.fs, p.method, p.consistency);
            for line in p.exclusion_lines() {
                println!("         Excluded  {line}");
            }
        }
        if !m.files.is_empty() {
            println!("  {} files and folders", m.files.len());
        }
    }
    for n in i.notes.iter().chain(i.problems.iter()) {
        println!("Note      {n}");
    }
    if i.manifest.as_ref().is_none_or(|m| m.kind != "files") {
        match &i.restore_blocked {
            Some(why) => println!("Restore   refused: {why}"),
            None => println!("Restore   allowed: every chunk was checked"),
        }
    }
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let Some(cmd) = args.first().map(String::as_str) else { usage() };
    for problem in app_lib::ops::mount_read_only() {
        eprintln!("{problem}");
    }
    match cmd {
        "disks" => disks(),
        "allow-writing" => {
            let disk: u32 = args.get(1).and_then(|v| v.parse().ok()).unwrap_or_else(|| usage());
            // The device that is there now is the one the person is asked about.
            let instance = app_lib::ops::layout().as_array().into_iter().flatten().find(|d| d["number"] == disk).and_then(|d| d["instance"].as_str().map(String::from)).unwrap_or_else(|| fail("No such disk."));
            eprintln!("Windows will write to disk {disk}, also on its own, which can destroy deleted files. Type ALLOW to go on.");
            let mut typed = String::new();
            let _ = std::io::stdin().read_line(&mut typed);
            if typed.trim() != "ALLOW" {
                fail("Not confirmed. Nothing was changed.");
            }
            app_lib::ops::allow_writing(disk, &instance).unwrap_or_else(|e| fail(e));
            if app_lib::ops::layout().as_array().into_iter().flatten().any(|d| d["number"] == disk && d["offline"] == true) {
                println!("Writing to disk {disk} is allowed until restart. It stays offline (same disk ID as another disk): bring it online in the recovery window.");
            } else {
                println!("Disk {disk} is writable until restart.");
            }
        }
        "info" => info(args.get(1).unwrap_or_else(|| usage())),
        "verify" => {
            let path = args.get(1).unwrap_or_else(|| usage()).clone();
            let chunks = flag(&args, "--chunks");
            if chunks {
                unlock(&path);
            }
            engine::archive_validate(path, if chunks { "chunks" } else { "structure" }.into()).unwrap_or_else(|e| fail(e));
            let r = wait();
            println!("{}", r["summary"].as_str().unwrap_or("Valid."));
        }
        "test" => {
            let path = args.get(1).unwrap_or_else(|| usage()).clone();
            let folder = value(&args, "--folder").unwrap_or_else(|| usage());
            unlock(&path);
            engine::restore_test(path, folder).unwrap_or_else(|e| fail(e));
            let r = wait();
            println!("{}", r["level"].as_str().unwrap_or(""));
        }
        "salvage" => {
            let path = args.get(1).unwrap_or_else(|| usage()).clone();
            let folder = value(&args, "--to").unwrap_or_else(|| usage());
            unlock(&path);
            engine::archive_salvage(path, folder).unwrap_or_else(|e| fail(e));
            let r = wait();
            println!("{}", r["summary"].as_str().unwrap_or(""));
        }
        "restore" => {
            let path = args.get(1).unwrap_or_else(|| usage()).clone();
            let disk: u32 = value(&args, "--disk").and_then(|v| v.parse().ok()).unwrap_or_else(|| usage());
            unlock(&path);
            let target = engine::backup_disks().as_array().into_iter().flatten().find(|d| d["number"].as_u64() == Some(u64::from(disk))).cloned().unwrap_or_else(|| fail("No such disk."));
            let req = RestoreRequest {
                archive: path,
                scope: Scope::Disk { new_identity: !flag(&args, "--keep-id") },
                target: disk,
                target_id: target["id"].as_str().unwrap_or("").into(),
                verify: !flag(&args, "--no-verify"),
                assign_letters: flag(&args, "--letters"),
            };
            let plan = engine::restore_plan(req.clone()).unwrap_or_else(|e| fail(e));
            println!("Destination: disk {disk}, {} ({}, {}-byte sectors)", plan.target_model, mb(plan.target_size), plan.target_sector);
            println!("Writes {} in {} chunks. Everything on the disk is replaced:", mb(plan.bytes), plan.chunks);
            for o in &plan.overwritten {
                println!("  - {o}");
            }
            for w in &plan.warnings {
                println!("Warning: {w}");
            }
            let typed = ask(&format!("Type {} to continue: ", plan.confirm));
            engine::restore_start(req, typed).unwrap_or_else(|e| fail(e));
            let r = wait();
            println!("{}", r["verification"]["level"].as_str().unwrap_or("Restored (not verified)."));
            for p in r["done"]["patched"].as_array().into_iter().flatten() {
                println!("{}", p.as_str().unwrap_or(""));
            }
        }
        "backup" => {
            let disk: u32 = value(&args, "--disk").and_then(|v| v.parse().ok()).unwrap_or_else(|| usage());
            let to = value(&args, "--to").unwrap_or_else(|| usage());
            let d = engine::backup_disks().as_array().into_iter().flatten().find(|x| x["number"].as_u64() == Some(u64::from(disk))).cloned().unwrap_or_else(|| fail("No such disk."));
            let parts: Vec<u64> = value(&args, "--parts").map(|v| v.split(',').filter_map(|x| x.trim().parse().ok()).collect()).unwrap_or_default();
            let compression = if flag(&args, "--store") {
                Compression { algorithm: Algorithm::None, level: 0, skip_random: true }
            } else if flag(&args, "--lz4") {
                Compression { algorithm: Algorithm::Lz4, level: 0, skip_random: true }
            } else {
                Compression { algorithm: Algorithm::Zstd, level: value(&args, "--zstd").and_then(|v| v.parse().ok()).unwrap_or(3), skip_random: true }
            };
            let password = if flag(&args, "--encrypt") {
                let a = secret("New archive password: ");
                if secret("Repeat it: ") != a {
                    fail("The passwords differ.");
                }
                Some(a)
            } else {
                println!("Warning: the archive will NOT be encrypted (use --encrypt).");
                None
            };
            let req = BackupRequest {
                kind: "disk".into(),
                source: Some(SourceRequest {
                    disk,
                    disk_id: d["id"].as_str().unwrap_or("").into(),
                    whole_disk: parts.is_empty(),
                    parts,
                    excluded: vec![],
                    method: if flag(&args, "--every-sector") { "every".into() } else { "auto".into() },
                    raw_allowed: true,
                    // No VSS in the recovery environment: volumes are locked instead.
                    live: "offline".into(),
                    force_dismount: flag(&args, "--force-dismount"),
                }),
                files: vec![],
                files_live: String::new(),
                destination: to,
                split_mb: value(&args, "--split").and_then(|v| v.parse().ok()).unwrap_or(0),
                description: "Backup from the Dewako recovery console".into(),
                tags: vec!["recovery-console".into()],
                compression,
                password,
                recovery_key: None,
                perf_mode: "auto".into(),
                perf: None,
                on_error: "skip".into(),
                verify: "chunks".into(),
                restore_test: false,
                restore_test_folder: None,
            };
            engine::backup_start(req).unwrap_or_else(|e| fail(e));
            let r = wait();
            println!("Done: {}", r["paths"]);
            println!("Verification: {}", r["verification"]);
        }
        "resume" => {
            let open = engine::backup_interrupted();
            let Some(id) = args.get(1) else {
                if open.is_empty() {
                    println!("No interrupted backups or restores.");
                }
                for j in &open {
                    println!("{}  {}  {}", j["id"].as_str().unwrap_or(""), j["kind"].as_str().unwrap_or(""), j["partial"].as_str().or(j["request"]["archive"].as_str()).unwrap_or(""));
                }
                return;
            };
            let j = open.iter().find(|j| j["id"] == id.as_str()).cloned().unwrap_or_else(|| fail("No such interrupted job."));
            if j["kind"] == "backup" {
                let pw = if j["request"]["password"].is_null() { secret("Archive password (empty if it is not encrypted): ") } else { String::new() };
                engine::backup_resume(id.clone(), (!pw.is_empty()).then_some(pw)).unwrap_or_else(|e| fail(e));
            } else {
                unlock(j["request"]["archive"].as_str().unwrap_or(""));
                engine::restore_resume(id.clone()).unwrap_or_else(|e| fail(e));
            }
            wait();
            println!("Continued and finished.");
        }
        _ => usage(),
    }
}
