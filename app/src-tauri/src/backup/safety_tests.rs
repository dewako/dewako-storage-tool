//! Regression tests for continuing an interrupted backup (U-1) and for what may be
//! restored to a disk (B-1). Every state is made from a synthetic in-memory disk, in a
//! temporary folder.
use super::archive::{Archive, Secrets};
use super::capture::{self, Choice, Extent, Opener, Performance, Stats};
use super::codec::Compression;
use super::crypto::Kdf;
use super::manifest::Manifest;
use super::source::{self, Selection};
use super::tests::{Made, add_noise, manifest, opener, source_disk, tmpdir};
use super::*;
use crate::storage::device::{Device, Memory};
use crate::storage::table;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering::Relaxed};
use zeroize::Zeroizing;

const CHUNK: u32 = 256 * 1024;
const PW: &str = "pw";

/// A finished archive of a whole synthetic disk, captured sector by sector, with what is
/// needed to continue it.
struct Fixture {
    made: Made,
    disk: Arc<Memory>,
    pieces: Vec<Extent>,
    manifest: Manifest,
    password: Option<&'static str>,
}

fn perf() -> Performance {
    Performance { chunk_size: CHUNK, workers: 2, readers: 1, window: 4, background: false, on_error: "stop".into() }
}

fn fixture(encrypted: bool, split: u64) -> Fixture {
    let mem = source_disk(true, 512);
    if split > 0 {
        add_noise(&mem);
    }
    let disk = Arc::new(mem);
    let src: Arc<dyn Device> = disk.clone();
    let dir = tmpdir("safety");
    let path = dir.join("B.dsb");
    let t = table::read_table(src.as_ref()).unwrap();
    let sel = Selection { whole_disk: true, parts: vec![], excluded: vec![] };
    let b = source::build(src.as_ref(), &t, &sel, Choice::EverySector, true, &[], &|_| "x".into(), &|_| (String::new(), String::new())).unwrap();
    let pieces = capture::pieces(&b.extents, u64::from(CHUNK));
    let m = manifest(src.as_ref(), &t, &b, "disk", Compression::RECOMMENDED, CHUNK, &pieces);
    let password = encrypted.then_some(PW);
    let job = Job {
        path: &path,
        split,
        secrets: password.map(|p| Secrets { password: Some(Zeroizing::new(p.into())), recovery: None, kdf: Kdf::TEST }),
        manifest: m.clone(),
        pieces: pieces.clone(),
        perf: perf(),
        open: opener(src),
        stats: Arc::new(Stats::default()),
        cancel: &AtomicBool::new(false),
    };
    backup(job, &mut |_, _, _| {}).unwrap().0.publish().unwrap();
    Fixture { made: Made { path, dir }, disk, pieces, manifest: m, password }
}

/// The variants every state is tried in: plain, encrypted, split in parts.
fn variants() -> [(&'static str, Fixture); 3] {
    [("plain", fixture(false, 0)), ("encrypted", fixture(true, 0)), ("split", fixture(false, archive::MIN_SPLIT))]
}

/// Where a backup can stop, leaving `.partial` files.
#[derive(Clone, Copy, Debug)]
enum Stopped {
    /// Half way through the chunks.
    Midway,
    /// Every chunk written, nothing after them.
    Chunks,
    /// The index written.
    Index,
    /// The index and the results written.
    Results,
    /// Everything written, the parts not yet given their final names.
    Trailer,
}
const STOPPED: [Stopped; 5] = [Stopped::Midway, Stopped::Chunks, Stopped::Index, Stopped::Results, Stopped::Trailer];

/// Turns the finished archive back into what a backup stopped at `at` leaves behind,
/// and returns the first part's name.
fn interrupt(f: &Fixture, at: Stopped) -> std::path::PathBuf {
    let mut a = Archive::open(&f.made.path).unwrap();
    if let Some(p) = f.password {
        a.unlock_password(p).unwrap();
    }
    let t = a.trailer.clone().unwrap();
    let midway = a.index().unwrap()[f.pieces.len() / 2].at;
    let end = match at {
        Stopped::Midway => midway,
        Stopped::Chunks => t.index_at,
        Stopped::Index => t.results_at,
        Stopped::Results => t.stream_len - format::TRAILER as u64,
        Stopped::Trailer => t.stream_len,
    };
    let finals = a.paths();
    drop(a);
    for p in &finals {
        std::fs::rename(p, format!("{}.partial", p.display())).unwrap();
    }
    let first = std::path::PathBuf::from(format!("{}.partial", f.made.path.display()));
    let a = Archive::open(&first).unwrap();
    archive::truncate_partial(&a, end).unwrap();
    first
}

/// A source that stops answering after `good` reads.
fn failing_after(disk: &Arc<Memory>, good: u64) -> Opener {
    struct Failing(Arc<Memory>, Arc<AtomicU64>, u64);
    impl Device for Failing {
        fn read_at(&self, o: u64, b: &mut [u8]) -> std::io::Result<()> {
            if self.1.fetch_add(1, Relaxed) >= self.2 {
                return Err(std::io::Error::other("device removed"));
            }
            self.0.read_at(o, b)
        }
        fn write_at(&self, _: u64, _: &[u8]) -> std::io::Result<()> {
            unreachable!()
        }
        fn flush(&self) -> std::io::Result<()> {
            Ok(())
        }
        fn len(&self) -> u64 {
            self.0.len()
        }
        fn sector(&self) -> u64 {
            512
        }
    }
    let (disk, reads) = (disk.clone(), Arc::new(AtomicU64::new(0)));
    Arc::new(move |_| Ok(Box::new(Failing(disk.clone(), reads.clone(), good)) as Box<dyn Device>))
}

fn healthy(f: &Fixture) -> Opener {
    opener(f.disk.clone() as Arc<dyn Device>)
}

/// Continues the backup and gives it its final names.
fn finish(f: &Fixture, partial: &std::path::Path, open: Opener, cancel: &AtomicBool) -> Result<Vec<std::path::PathBuf>, String> {
    resume(partial, f.password, &f.pieces, &f.manifest.plan_hash, &perf(), open, Arc::new(Stats::default()), cancel, &mut |_, _, _| {}, &mut |_, _, _| {})
        .and_then(|(sealed, _)| sealed.publish())
}

/// Every chunk of the finished archive holds exactly what the source holds there.
fn assert_holds_the_source(f: &Fixture, what: &str) {
    let mut a = Archive::open(&f.made.path).unwrap();
    if let Some(p) = f.password {
        a.unlock_password(p).unwrap();
    }
    a.structure(&mut |_, _| {}, &|| false, true).unwrap_or_else(|e| panic!("{what}: {e}"));
    let idx = a.index().unwrap();
    assert_eq!(idx.len(), f.pieces.len(), "{what}");
    for (e, p) in idx.iter().zip(&f.pieces) {
        let want = f.disk.read_vec(p.source_offset, p.length as usize).unwrap();
        assert!(e.prelude.source == p.offset && a.read_chunk(e).unwrap() == want, "{what}: the chunk for byte {}", p.offset);
    }
}

// ---------------------------------------------------------------- U-1

#[test]
fn continuing_works_from_every_place_a_backup_can_stop() {
    for (name, f) in variants() {
        for at in STOPPED {
            let what = format!("{name} {at:?}");
            let partial = interrupt(&f, at);
            let paths = finish(&f, &partial, healthy(&f), &AtomicBool::new(false)).unwrap_or_else(|e| panic!("{what}: {e}"));
            assert_eq!(paths[0], f.made.path, "{what}");
            assert!(!partial.exists(), "{what}");
            assert_holds_the_source(&f, &what);
        }
    }
}

#[test]
fn a_continuation_that_fails_can_be_continued_again() {
    for (name, f) in variants() {
        for at in STOPPED {
            let what = format!("{name} {at:?}");
            let partial = interrupt(&f, at);
            // The source disconnects, then the user cancels, then both are fine.
            let e = finish(&f, &partial, failing_after(&f.disk, 3), &AtomicBool::new(false)).expect_err(&what);
            assert!(!f.made.path.exists(), "{what}: {e}");
            finish(&f, &partial, healthy(&f), &AtomicBool::new(true)).expect_err(&what);
            assert!(!f.made.path.exists(), "{what}");
            finish(&f, &partial, healthy(&f), &AtomicBool::new(false)).unwrap_or_else(|e| panic!("{what}: {e}"));
            assert_holds_the_source(&f, &what);
            for p in Archive::open(&f.made.path).unwrap().paths() {
                assert!(p.exists(), "{what}");
            }
        }
    }
}

/// A source that stops while the rest is being captured, after the archive was cut back.
#[test]
fn a_continuation_that_fails_while_capturing_is_never_a_finished_archive() {
    for (name, f) in variants() {
        let partial = interrupt(&f, Stopped::Midway);
        let good = f.pieces.len() as u64 / 2 + 20;
        finish(&f, &partial, failing_after(&f.disk, good), &AtomicBool::new(false)).expect_err(name);
        let a = Archive::open(&partial).unwrap();
        assert!(a.trailer.is_none(), "{name}");
        finish(&f, &partial, healthy(&f), &AtomicBool::new(false)).unwrap_or_else(|e| panic!("{name}: {e}"));
        assert_holds_the_source(&f, name);
    }
}

// ---------------------------------------------------------------- B-1

/// Nothing here can reach a disk: a restore that got past the archive checks would stop
/// at disk 4094, which does not exist.
#[cfg(windows)]
mod gate {
    use super::super::engine::{self, RestoreJournal, RestoreRequest};
    use super::super::restore::Scope;
    use super::super::verification::{self, Check};
    use super::super::tests::MIB;
    use super::*;
    use std::path::{Path, PathBuf};

    fn request(path: &Path) -> RestoreRequest {
        RestoreRequest { archive: path.display().to_string(), scope: Scope::Disk { new_identity: false }, target: 4094, target_id: "none".into(), verify: true, assign_letters: false }
    }

    /// What planning, starting and continuing a restore all ask first.
    fn gate(path: &Path, password: Option<&str>) -> Result<(), String> {
        if let Some(p) = password {
            // A trailer that does not authenticate is one of the states tried.
            engine::archive_unlock(path.display().to_string(), p.into(), "password".into()).map(drop)?;
        }
        engine::load_for_restore(&request(path)).map(drop)
    }

    #[track_caller]
    fn refused(r: Result<(), String>, with: &str, what: &str) {
        let e = r.expect_err(what);
        assert!(e.contains(with), "{what}: {e}");
    }

    fn open(path: &Path, password: Option<&str>) -> Archive {
        let mut a = Archive::open(path).unwrap();
        if let Some(p) = password {
            a.unlock_password(p).unwrap();
        }
        a
    }

    fn check(path: &Path, password: Option<&str>, check: Check) -> Result<(), String> {
        verification::check(&mut open(path, password), check, &mut |_, _| {}, &|| false).map(drop)
    }

    /// A check that ran and ended this way.
    fn report(path: &Path, password: Option<&str>, check: Check, result: Result<(), &str>) {
        let a = open(path, password);
        verification::begin(&a, check).unwrap().record(&a, result).unwrap();
    }

    /// Changes one byte of a part; the same call changes it back.
    fn flip(part: &Path, at: u64) {
        use std::io::{Read, Seek, SeekFrom, Write};
        let mut f = std::fs::OpenOptions::new().read(true).write(true).open(part).unwrap();
        let mut b = [0u8];
        f.seek(SeekFrom::Start(at)).unwrap();
        f.read_exact(&mut b).unwrap();
        f.seek(SeekFrom::Start(at)).unwrap();
        f.write_all(&[b[0] ^ 0x20]).unwrap();
    }

    /// Byte offsets, in a single-part archive, inside a chunk's payload, its record
    /// header, the index, the results and the trailer.
    fn places(path: &Path, password: Option<&str>) -> [(&'static str, u64); 5] {
        let mut a = open(path, password);
        let t = a.trailer.clone().unwrap();
        let chunk = a.index().unwrap()[1].at;
        let record = format::RECORD as u64;
        [("chunk", chunk + record + 4), ("record header", chunk + 9), ("index", t.index_at + record + 2), ("results", t.results_at + record + 2), ("trailer", t.stream_len - 3)]
    }

    fn files(path: &Path, password: Option<&str>) -> Vec<Vec<u8>> {
        open(path, password).paths().iter().map(|p| std::fs::read(p).unwrap()).collect()
    }

    #[test]
    fn a_backup_that_was_never_checked_is_refused() {
        for (name, f) in variants() {
            refused(gate(&f.made.path, f.password), "Check every chunk", name);
        }
    }

    #[test]
    fn a_backup_that_passed_every_chunk_check_is_allowed_and_stays_unchanged() {
        for (name, f) in variants() {
            let before = files(&f.made.path, f.password);
            check(&f.made.path, f.password, Check::Chunks).unwrap();
            gate(&f.made.path, f.password).unwrap_or_else(|e| panic!("{name}: {e}"));
            check(&f.made.path, f.password, Check::Chunks).unwrap();
            check(&f.made.path, f.password, Check::Structure).unwrap();
            gate(&f.made.path, f.password).unwrap_or_else(|e| panic!("{name} again: {e}"));
            verification::before_writing(&mut open(&f.made.path, f.password), &mut |_, _| {}, &|| false).unwrap_or_else(|e| panic!("{name}: {e}"));
            assert_eq!(files(&f.made.path, f.password), before, "{name}: a check changed the archive");
        }
    }

    #[test]
    fn a_structure_check_alone_does_not_allow_a_restore() {
        let f = fixture(false, 0);
        check(&f.made.path, None, Check::Structure).unwrap();
        refused(gate(&f.made.path, None), "Check every chunk", "structure only");
    }

    #[test]
    fn a_failed_check_blocks_until_a_later_check_of_every_chunk_passes() {
        for encrypted in [false, true] {
            let f = fixture(encrypted, 0);
            check(&f.made.path, f.password, Check::Chunks).unwrap();
            let (_, at) = places(&f.made.path, f.password)[0];
            flip(&f.made.path, at);
            check(&f.made.path, f.password, Check::Chunks).unwrap_err();
            refused(gate(&f.made.path, f.password), "failed", "after a failed check");
            flip(&f.made.path, at);
            // The bytes are good again, but the last word on them is the failure.
            refused(gate(&f.made.path, f.password), "failed", "before the next check");
            check(&f.made.path, f.password, Check::Structure).unwrap();
            refused(gate(&f.made.path, f.password), "Check every chunk", "a structure check is not enough");
            check(&f.made.path, f.password, Check::Chunks).unwrap();
            gate(&f.made.path, f.password).unwrap();
        }
    }

    #[test]
    fn a_failed_restore_test_blocks_until_a_restore_test_passes() {
        let f = fixture(true, 0);
        let path = &f.made.path;
        check(path, f.password, Check::Chunks).unwrap();
        report(path, f.password, Check::RestoreTest, Err("NTFS does not validate"));
        refused(gate(path, f.password), "NTFS does not validate", "failed restore test");
        check(path, f.password, Check::Chunks).unwrap();
        refused(gate(path, f.password), "restore test", "a chunk check does not answer a restore test");
        report(path, f.password, Check::RestoreTest, Ok(()));
        gate(path, f.password).unwrap();
    }

    #[test]
    fn an_interrupted_check_blocks_until_it_is_run_again() {
        let f = fixture(false, 0);
        let path = &f.made.path;
        check(path, None, Check::Chunks).unwrap();
        let seen = std::cell::Cell::new(0);
        let cancel_midway = || {
            seen.set(seen.get() + 1);
            seen.get() > 3
        };
        verification::check(&mut open(path, None), Check::Chunks, &mut |_, _| {}, &cancel_midway).unwrap_err();
        refused(gate(path, None), "interrupted", "cancelled check");
        check(path, None, Check::Chunks).unwrap();
        gate(path, None).unwrap();
        // A restore test that never reported back (the program stopped).
        verification::begin(&open(path, None), Check::RestoreTest).unwrap();
        refused(gate(path, None), "interrupted", "unfinished restore test");
    }

    #[test]
    fn a_missing_damaged_or_forged_result_is_refused() {
        for encrypted in [false, true] {
            let f = fixture(encrypted, 0);
            let path = &f.made.path;
            check(path, f.password, Check::Chunks).unwrap();
            let record = verification::record_path(&open(path, f.password));
            let good = std::fs::read_to_string(&record).unwrap();
            for (what, text) in [
                ("garbage", "not a record".to_string()),
                ("empty", String::new()),
                ("edited", good.replace("\"passed\"", "\"failed\"")),
                ("unsigned", { let mut v: serde_json::Value = serde_json::from_str(&good).unwrap(); v["mac"] = "".into(); v.to_string() }),
                ("another format", { let mut v: serde_json::Value = serde_json::from_str(&good).unwrap(); v["format"] = 2.into(); v.to_string() }),
            ] {
                std::fs::write(&record, text).unwrap();
                refused(gate(path, f.password), "verification record", what);
                std::fs::write(&record, &good).unwrap();
                gate(path, f.password).unwrap();
            }
            std::fs::remove_file(&record).unwrap();
            refused(gate(path, f.password), "Check every chunk", "removed");
        }
    }

    /// An encrypted archive's record cannot be made up without the password.
    #[test]
    fn a_pass_for_an_encrypted_archive_needs_its_key() {
        let f = fixture(true, 0);
        let path = &f.made.path;
        // Checking the structure without the password may only ever add a failure.
        verification::check(&mut Archive::open(path).unwrap(), Check::Structure, &mut |_, _| {}, &|| false).unwrap();
        refused(gate(path, f.password), "Check every chunk", "locked structure check");
        check(path, f.password, Check::Chunks).unwrap();
        gate(path, f.password).unwrap();
        let (_, at) = places(path, f.password)[0];
        flip(path, at);
        verification::check(&mut Archive::open(path).unwrap(), Check::Structure, &mut |_, _| {}, &|| false).unwrap_err();
        flip(path, at);
        gate(path, f.password).expect_err("a failure found without the password");
        check(path, f.password, Check::Chunks).unwrap();
        gate(path, f.password).unwrap();
    }

    #[test]
    fn a_changed_archive_does_not_inherit_the_verdict() {
        for encrypted in [false, true] {
            let f = fixture(encrypted, 0);
            let path = &f.made.path;
            check(path, f.password, Check::Chunks).unwrap();
            let before_writing = || verification::before_writing(&mut open(path, f.password), &mut |_, _| {}, &|| false);
            for (what, at) in places(path, f.password).into_iter().take(4) {
                flip(path, at);
                before_writing().expect_err(what);
                flip(path, at);
                // What was found stays on record until every chunk has passed again.
                before_writing().expect_err(what);
                check(path, f.password, Check::Chunks).unwrap();
                before_writing().unwrap_or_else(|e| panic!("{what}: {e}"));
            }
            // Another backup under the same name does not get the first one's pass.
            let other = fixture(encrypted, 0);
            std::fs::copy(&other.made.path, path).unwrap();
            refused(gate(path, f.password), "another version", "replaced archive");
        }
    }

    #[test]
    fn a_damaged_archive_fails_its_check_and_is_refused() {
        for encrypted in [false, true] {
            let f = fixture(encrypted, 0);
            let path = &f.made.path;
            check(path, f.password, Check::Chunks).unwrap();
            for (what, at) in places(path, f.password).into_iter().take(4) {
                flip(path, at);
                check(path, f.password, Check::Chunks).expect_err(what);
                gate(path, f.password).expect_err(what);
                flip(path, at);
                check(path, f.password, Check::Chunks).unwrap();
                gate(path, f.password).unwrap();
            }
            // The trailer: whether or not the archive was unlocked earlier.
            let (_, at) = places(path, f.password)[4];
            flip(path, at);
            engine::load_for_restore(&request(path)).map(drop).expect_err("damaged trailer");
            flip(path, at);
            // Cut short.
            let whole = std::fs::read(path).unwrap();
            for keep in [whole.len() - 1, whole.len() - format::TRAILER, whole.len() / 2] {
                std::fs::write(path, &whole[..keep]).unwrap();
                gate(path, f.password).expect_err("truncated");
            }
        }
    }

    #[test]
    fn an_interrupted_backup_is_refused_even_with_an_earlier_pass() {
        for (name, f) in variants() {
            check(&f.made.path, f.password, Check::Chunks).unwrap();
            for at in STOPPED {
                let passed = files(&f.made.path, f.password);
                let partial = interrupt(&f, at);
                let what = format!("{name} {at:?}");
                gate(&partial, f.password).expect_err(&what);
                // A source that changed: the continuation fails and leaves it refused.
                finish(&f, &partial, failing_after(&f.disk, 3), &AtomicBool::new(false)).expect_err(&what);
                gate(&partial, f.password).expect_err(&what);
                finish(&f, &partial, healthy(&f), &AtomicBool::new(false)).unwrap();
                // The continued archive has to be checked itself. Unless it came out byte for
                // byte the one that passed: without encryption only the timings in the
                // results differ between two runs, and they can coincide.
                let same = files(&f.made.path, f.password) == passed;
                assert_eq!(gate(&f.made.path, f.password).is_ok(), same, "{what}");
                check(&f.made.path, f.password, Check::Chunks).unwrap();
                gate(&f.made.path, f.password).unwrap_or_else(|e| panic!("{what}: {e}"));
            }
        }
    }

    // ------------------------------------------------ results that cannot be saved
    //
    // A record that cannot be rewritten (write protection, a read-only file) keeps its old
    // text. That old text must never be what authorizes a restore after something failed.

    fn read_only(path: &Path, on: bool) {
        let mut p = std::fs::metadata(path).unwrap().permissions();
        p.set_readonly(on);
        std::fs::set_permissions(path, p).unwrap();
    }

    fn record_of(path: &Path, password: Option<&str>) -> PathBuf {
        verification::record_path(&open(path, password))
    }

    /// The archive and its record as another run of the program finds them: under other
    /// names, so that nothing this run holds in memory applies.
    fn after_a_restart(f: &Fixture) -> PathBuf {
        let dir = f.made.dir.join("restarted");
        let _ = std::fs::create_dir(&dir);
        let parts = open(&f.made.path, f.password).paths();
        for p in parts.iter().chain([&record_of(&f.made.path, f.password)]) {
            let to = dir.join(p.file_name().unwrap());
            std::fs::copy(p, &to).unwrap();
            read_only(&to, false);
        }
        dir.join(f.made.path.file_name().unwrap())
    }

    /// The last chunk, so that a check reports progress before it gets there.
    fn late_in_the_archive(path: &Path, password: Option<&str>) -> u64 {
        open(path, password).index().unwrap().last().unwrap().at + format::RECORD as u64 + 4
    }

    #[test]
    fn a_check_whose_result_cannot_be_saved_is_not_run() {
        for encrypted in [false, true] {
            let f = fixture(encrypted, 0);
            let path = &f.made.path;
            check(path, f.password, Check::Chunks).unwrap();
            let record = record_of(path, f.password);
            let passed = std::fs::read(&record).unwrap();
            let at = late_in_the_archive(path, f.password);
            read_only(&record, true);
            flip(path, at);
            refused(check(path, f.password, Check::Chunks), "cannot be saved", "a check of every chunk");
            refused(check(path, f.password, Check::Structure), "cannot be saved", "a structure check");
            // Without the password too.
            refused(verification::check(&mut Archive::open(path).unwrap(), Check::Structure, &mut |_, _| {}, &|| false).map(drop), "cannot be saved", "a check without the password");
            assert_eq!(std::fs::read(&record).unwrap(), passed);
            refused(gate(path, f.password), "cannot be saved", "while it cannot be saved");
            read_only(&record, false);
            // The damage is still found before anything is written, and stays on record.
            verification::before_writing(&mut open(path, f.password), &mut |_, _| {}, &|| false).unwrap_err();
            flip(path, at);
            refused(gate(&after_a_restart(&f), f.password), "failed", "after a restart");
        }
    }

    #[test]
    fn a_record_that_cannot_be_saved_blocks_the_restore_but_not_salvage() {
        for encrypted in [false, true] {
            let f = fixture(encrypted, 0);
            let path = &f.made.path;
            check(path, f.password, Check::Chunks).unwrap();
            gate(path, f.password).unwrap();
            let record = record_of(path, f.password);
            let passed = std::fs::read(&record).unwrap();
            read_only(&record, true);
            refused(gate(path, f.password), "cannot be saved", "read-only record");
            refused(verification::before_writing(&mut open(path, f.password), &mut |_, _| {}, &|| false), "cannot be saved", "before writing");
            let s = super::super::salvage::salvage(&mut open(path, f.password), &f.made.dir, &AtomicBool::new(false), &mut |_, _| {}).unwrap();
            assert_eq!(s.chunks, f.pieces.len() as u64);
            read_only(&record, false);
            assert_eq!(std::fs::read(&record).unwrap(), passed, "asking did not change the record");
            gate(path, f.password).unwrap();
        }
    }

    /// The record stops being writable while the check is running: what is on disk by then
    /// has to block on its own, whether the check went on to fail or to pass.
    #[test]
    fn a_record_that_is_lost_while_checking_leaves_the_archive_blocked() {
        for (encrypted, damaged) in [(false, true), (false, false), (true, true), (true, false)] {
            let what = format!("encrypted {encrypted}, damaged {damaged}");
            let f = fixture(encrypted, 0);
            let path = &f.made.path;
            check(path, f.password, Check::Chunks).unwrap();
            let record = record_of(path, f.password);
            let at = late_in_the_archive(path, f.password);
            if damaged {
                flip(path, at);
            }
            let r = verification::check(&mut open(path, f.password), Check::Chunks, &mut |_, _| read_only(&record, true), &|| false);
            assert_eq!(r.is_err(), damaged, "{what}");
            if damaged {
                flip(path, at);
            }
            refused(gate(&after_a_restart(&f), f.password), "never finished", &what);
            refused(gate(path, f.password), "cannot be saved", &what);
            read_only(&record, false);
            refused(gate(path, f.password), "never finished", &what);
            check(path, f.password, Check::Chunks).unwrap();
            gate(path, f.password).unwrap();
        }
    }

    /// The read before writing has to take the pass back before it looks: what it finds
    /// may not be savable afterwards.
    #[test]
    fn damage_found_before_writing_is_not_lost_with_the_record() {
        for encrypted in [false, true] {
            let f = fixture(encrypted, 0);
            let path = &f.made.path;
            check(path, f.password, Check::Chunks).unwrap();
            let record = record_of(path, f.password);
            let at = late_in_the_archive(path, f.password);
            flip(path, at);
            verification::before_writing(&mut open(path, f.password), &mut |_, _| read_only(&record, true), &|| false).unwrap_err();
            flip(path, at);
            refused(gate(&after_a_restart(&f), f.password), "never finished", "after a restart");
            read_only(&record, false);
        }
    }

    /// Cancelling a restore while the archive is read through is not a failure of it.
    #[test]
    fn cancelling_the_read_before_writing_leaves_the_earlier_pass() {
        let f = fixture(false, 0);
        check(&f.made.path, None, Check::Chunks).unwrap();
        let seen = std::cell::Cell::new(0);
        let cancel = || {
            seen.set(seen.get() + 1);
            seen.get() > 3
        };
        verification::before_writing(&mut open(&f.made.path, None), &mut |_, _| {}, &cancel).unwrap_err();
        gate(&f.made.path, None).unwrap();
    }

    /// Stop pressed while a read is failing: what was found is not a cancellation, and the
    /// earlier pass must not come back, even if the bytes read well the next time.
    #[test]
    fn a_failure_found_while_cancelling_does_not_bring_the_pass_back() {
        for encrypted in [false, true] {
            let f = fixture(encrypted, 0);
            let path = &f.made.path;
            check(path, f.password, Check::Chunks).unwrap();
            let at = late_in_the_archive(path, f.password);
            flip(path, at);
            // Stop is seen only after the damaged record has been looked at.
            let read = std::cell::Cell::new(0);
            let looked = std::cell::Cell::new(0);
            let stop = || {
                looked.set(looked.get() + 1);
                looked.get() > read.get() + 1
            };
            let e = verification::before_writing(&mut open(path, f.password), &mut |_, _| read.set(read.get() + 1), &stop).unwrap_err();
            assert!(e.contains("damaged"), "{e}");
            flip(path, at);
            refused(gate(&after_a_restart(&f), f.password), "failed", "after a restart");
            refused(gate(path, f.password), "failed", "in the same run");
        }
    }

    // ------------------------------------------------ two programs at once
    //
    // The app and `dsb` can be pointed at one backup at the same time. Windows keeps a
    // file's share mode per handle, so a second check made while a first one runs is in
    // the same position as another program's.

    /// The older check has read past the place that goes bad, and passes. What another one
    /// reports there must not be lost under that pass.
    #[test]
    fn a_failure_is_not_overwritten_by_a_check_that_started_before_it() {
        for encrypted in [false, true] {
            let f = fixture(encrypted, 0);
            let path = &f.made.path;
            check(path, f.password, Check::Chunks).unwrap();
            let at = open(path, f.password).index().unwrap()[0].at + format::RECORD as u64 + 4;
            let mut other = None;
            let mut older = |done: u64, total: u64| {
                if done == total && other.is_none() {
                    flip(path, at);
                    other = Some(check(path, f.password, Check::Chunks));
                    flip(path, at);
                }
            };
            verification::check(&mut open(path, f.password), Check::Chunks, &mut older, &|| false).unwrap();
            let e = other.unwrap().expect_err("the other check cannot have passed");
            if !e.contains("Another program") {
                refused(gate(path, f.password), "failed", "a failure another check reported was lost");
            }
            // Once the first has ended another runs, and what it finds stays.
            flip(path, at);
            check(path, f.password, Check::Chunks).unwrap_err();
            flip(path, at);
            refused(gate(&after_a_restart(&f), f.password), "failed", "after a restart");
        }
    }

    /// A cancelled read puts back what the record said before it. That must not be written
    /// over what another check reported meanwhile.
    #[test]
    fn a_cancelled_read_does_not_put_a_pass_back_over_a_failure() {
        for encrypted in [false, true] {
            let f = fixture(encrypted, 0);
            let path = &f.made.path;
            check(path, f.password, Check::Chunks).unwrap();
            let at = late_in_the_archive(path, f.password);
            let stop = std::cell::Cell::new(false);
            let mut other = None;
            let mut reading = |_, _| {
                if other.is_none() {
                    flip(path, at);
                    other = Some(check(path, f.password, Check::Chunks));
                    flip(path, at);
                    stop.set(true);
                }
            };
            verification::before_writing(&mut open(path, f.password), &mut reading, &|| stop.get()).unwrap_err();
            let e = other.unwrap().expect_err("the other check cannot have passed");
            if !e.contains("Another program") {
                refused(gate(path, f.password), "failed", "a failure another check reported was lost");
            }
        }
    }

    // ------------------------------------------------ a backup that does not open

    /// Ways for a finished backup to stop opening, or not whole, that go away again. Each
    /// returns the call that puts things right.
    fn breakages(path: &Path, password: Option<&str>) -> Vec<(&'static str, Box<dyn Fn()>, Box<dyn Fn()>)> {
        let parts = open(path, password).paths();
        let (first, last) = (parts[0].clone(), parts.last().unwrap().clone());
        let end = std::fs::metadata(&last).unwrap().len();
        let away = |part: &Path| {
            let (here, there) = (part.to_path_buf(), part.with_extension("away"));
            let (h, t) = (here.clone(), there.clone());
            (Box::new(move || std::fs::rename(&h, &t).unwrap()) as Box<dyn Fn()>, Box::new(move || std::fs::rename(&there, &here).unwrap()) as Box<dyn Fn()>)
        };
        let byte = |part: &Path, at: u64| {
            let (a, b) = (part.to_path_buf(), part.to_path_buf());
            (Box::new(move || flip(&a, at)) as Box<dyn Fn()>, Box::new(move || flip(&b, at)) as Box<dyn Fn()>)
        };
        let mut all = Vec::new();
        for (what, (broken, mended)) in [("header unreadable", byte(&first, 2)), ("first part gone", away(&first)), ("trailer unreadable", byte(&last, end - 3))] {
            all.push((what, broken, mended));
        }
        if parts.len() > 1 {
            let (broken, mended) = away(&parts[1]);
            all.push(("a part gone", broken, mended));
        }
        all
    }

    #[test]
    fn a_backup_that_did_not_open_loses_its_pass() {
        for (encrypted, split) in [(false, 0), (true, 0), (false, archive::MIN_SPLIT)] {
            let f = fixture(encrypted, split);
            let path = &f.made.path;
            for (what, broken, mended) in breakages(path, f.password) {
                check(path, f.password, Check::Chunks).unwrap();
                gate(path, f.password).unwrap_or_else(|e| panic!("{what}: {e}"));
                broken();
                gate(path, f.password).expect_err(what);
                mended();
                refused(gate(path, f.password), "Check every chunk", what);
                // Only every chunk answers it.
                check(path, f.password, Check::Structure).unwrap();
                refused(gate(path, f.password), "Check every chunk", what);
                check(path, f.password, Check::Chunks).unwrap();
                gate(path, f.password).unwrap_or_else(|e| panic!("{what}, checked again: {e}"));
            }
        }
    }

    /// `dsb` and the Archives screen open a backup before they check it, and stop there.
    #[test]
    fn a_backup_that_did_not_open_for_a_look_loses_its_pass() {
        let f = fixture(false, 0);
        let path = &f.made.path;
        check(path, None, Check::Chunks).unwrap();
        flip(path, 2);
        engine::archive_open(path.display().to_string()).map(drop).unwrap_err();
        flip(path, 2);
        refused(gate(path, None), "Check every chunk", "opened for a look");
    }

    /// The older check has its files open and goes on to pass.
    #[test]
    fn a_failure_to_open_is_not_covered_by_a_check_that_had_started() {
        let f = fixture(false, 0);
        let path = &f.made.path;
        check(path, None, Check::Chunks).unwrap();
        let mut seen = None;
        let mut older = |done: u64, total: u64| {
            if done == total && seen.is_none() {
                flip(path, 2);
                seen = Some(engine::archive_open(path.display().to_string()).map(drop));
                flip(path, 2);
            }
        };
        verification::check(&mut open(path, None), Check::Chunks, &mut older, &|| false).unwrap();
        seen.unwrap().unwrap_err();
        refused(gate(path, None), "Check every chunk", "while another check was running");
    }

    #[test]
    fn a_backup_that_was_never_checked_gets_no_file_for_failing_to_open() {
        let f = fixture(false, 0);
        let path = &f.made.path;
        let files = || std::fs::read_dir(&f.made.dir).unwrap().count();
        let before = files();
        flip(path, 2);
        gate(path, None).expect_err("header unreadable");
        flip(path, 2);
        assert_eq!(files(), before);
    }

    const HOLD: &str = "DSB_TEST_HOLD";

    /// The other program in the test below: checks the archive named in the environment and
    /// stays inside the check until told to go on. Does nothing in an ordinary test run.
    #[test]
    fn another_program_that_is_checking() {
        let Ok(path) = std::env::var(HOLD) else { return };
        let path = PathBuf::from(path);
        let (inside, go) = (path.with_extension("inside"), path.with_extension("go"));
        let mut held = false;
        let mut hold = |_, _| {
            if std::mem::replace(&mut held, true) {
                return;
            }
            std::fs::write(&inside, b"").unwrap();
            let since = std::time::Instant::now();
            while !go.exists() && since.elapsed().as_secs() < 120 {
                std::thread::sleep(std::time::Duration::from_millis(20));
            }
        };
        verification::check(&mut open(&path, None), Check::Chunks, &mut hold, &|| false).unwrap();
    }

    /// Killed with the test, so a failing one leaves no process behind.
    struct Other(std::process::Child);
    impl Drop for Other {
        fn drop(&mut self) {
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }

    #[test]
    fn a_second_process_cannot_check_or_restore_while_one_is_checking() {
        let f = fixture(false, 0);
        let path = &f.made.path;
        check(path, None, Check::Chunks).unwrap();
        let (inside, go) = (path.with_extension("inside"), path.with_extension("go"));
        for ends in ["finishes", "is killed"] {
            let _ = std::fs::remove_file(&inside);
            let _ = std::fs::remove_file(&go);
            let mut other = Other(
                std::process::Command::new(std::env::current_exe().unwrap())
                    .args(["--exact", "backup::safety_tests::gate::another_program_that_is_checking"])
                    .env(HOLD, path)
                    .spawn()
                    .unwrap(),
            );
            let child = &mut other.0;
            let since = std::time::Instant::now();
            while !inside.exists() {
                assert!(since.elapsed().as_secs() < 60 && child.try_wait().unwrap().is_none(), "the other program did not start checking");
                std::thread::sleep(std::time::Duration::from_millis(20));
            }
            refused(check(path, None, Check::Chunks), "Another program", ends);
            refused(check(path, None, Check::Structure), "Another program", ends);
            refused(verification::before_writing(&mut open(path, None), &mut |_, _| {}, &|| false), "Another program", ends);
            gate(path, None).expect_err("while it is being checked");
            if ends == "finishes" {
                std::fs::write(&go, b"").unwrap();
                assert!(child.wait().unwrap().success());
                gate(path, None).unwrap();
            } else {
                child.kill().unwrap();
                child.wait().unwrap();
                // Its check never finished, and it holds nothing any more.
                refused(gate(path, None), "never finished", ends);
                check(path, None, Check::Chunks).unwrap();
                gate(path, None).unwrap();
            }
        }
    }

    #[test]
    fn a_locked_structure_check_that_passes_leaves_the_record_as_it_was() {
        let f = fixture(true, 0);
        let path = &f.made.path;
        check(path, f.password, Check::Chunks).unwrap();
        let passed = std::fs::read(record_of(path, f.password)).unwrap();
        verification::check(&mut Archive::open(path).unwrap(), Check::Structure, &mut |_, _| {}, &|| false).unwrap();
        assert_eq!(std::fs::read(record_of(path, f.password)).unwrap(), passed);
    }

    /// A finished archive whose trailer no longer reads has failed, even though the bytes
    /// may read well again later.
    #[test]
    fn a_check_that_finds_no_trailer_takes_the_pass_back() {
        for encrypted in [false, true] {
            let f = fixture(encrypted, 0);
            let path = &f.made.path;
            check(path, f.password, Check::Chunks).unwrap();
            let len = std::fs::metadata(path).unwrap().len();
            flip(path, len - format::TRAILER as u64);
            verification::check(&mut Archive::open(path).unwrap(), Check::Structure, &mut |_, _| {}, &|| false).unwrap_err();
            flip(path, len - format::TRAILER as u64);
            gate(path, f.password).expect_err("after the trailer read badly");
            check(path, f.password, Check::Chunks).unwrap();
            gate(path, f.password).unwrap();
        }
    }

    #[test]
    fn nothing_is_checked_or_restored_where_the_record_cannot_be_written() {
        let f = fixture(false, 0);
        let path = &f.made.path;
        // A folder where the record belongs: it can be neither read nor written.
        std::fs::create_dir(record_of(path, None)).unwrap();
        refused(check(path, None, Check::Chunks), "cannot be saved", "check");
        refused(gate(path, None), "cannot be saved", "restore");
    }

    #[test]
    fn every_way_of_restoring_refuses_the_same_archives() {
        let f = fixture(false, 0);
        let path = &f.made.path;
        let journal = || RestoreJournal {
            kind: "restore".into(), id: "none".into(), created: 0, request: request(path), new_id: None,
            digest: String::new(), chunks_done: 0, target_model: String::new(),
        };
        let all = |with: &str| {
            refused(engine::restore_plan(request(path)).map(drop), with, "restore_plan");
            refused(engine::restore_start(request(path), "ERASE DISK 4094".into()).map(drop), with, "restore_start");
            refused(engine::run_restore("none", request(path), None).map(drop), with, "run_restore");
            refused(engine::run_restore("none", request(path), Some(journal())).map(drop), with, "restore_resume");
        };
        all("Check every chunk");
        // Changed after it was checked: the restore job reads it through before the disk.
        check(path, None, Check::Chunks).unwrap();
        let (_, at) = places(path, None)[0];
        flip(path, at);
        refused(engine::run_restore("none", request(path), None).map(drop), "damaged", "changed archive");
        refused(engine::run_restore("none", request(path), Some(journal())).map(drop), "damaged", "changed archive, continued");
    }

    // ------------------------------------------------ what the screens and tools call

    #[test]
    fn opening_an_archive_says_why_it_cannot_be_restored() {
        let f = fixture(false, 0);
        let why = engine::archive_open(f.made.path.display().to_string()).unwrap().restore_blocked;
        assert!(why.unwrap().contains("Check every chunk"));
        check(&f.made.path, None, Check::Chunks).unwrap();
        assert_eq!(engine::archive_open(f.made.path.display().to_string()).unwrap().restore_blocked, None);
    }

    /// A damaged trailer must not lock the data away, and must not become restorable.
    #[test]
    fn an_encrypted_archive_with_a_damaged_trailer_can_be_salvaged_but_not_restored() {
        let f = fixture(true, 0);
        check(&f.made.path, f.password, Check::Chunks).unwrap();
        let (_, at) = places(&f.made.path, f.password)[4];
        flip(&f.made.path, at);
        let info = engine::archive_unlock(f.made.path.display().to_string(), PW.into(), "password".into()).unwrap();
        assert!(info.unlocked);
        let mut a = engine::open_archive(&f.made.path, true).unwrap();
        let s = super::super::salvage::salvage(&mut a, &f.made.dir, &AtomicBool::new(false), &mut |_, _| {}).unwrap();
        assert_eq!(s.chunks, f.pieces.len() as u64);
        engine::load_for_restore(&request(&f.made.path)).map(drop).expect_err("damaged trailer");
        // A wrong password is still just a wrong password.
        engine::archive_unlock(f.made.path.display().to_string(), "no".into(), "password".into()).map(drop).expect_err("wrong password");
    }

    #[test]
    fn a_restore_test_leaves_its_result_beside_the_archive() {
        let dir = tmpdir("test-record");
        std::fs::write(dir.join("a.bin"), vec![3u8; 2 << 20]).unwrap();
        let c = super::super::files::collect(&[dir.join("a.bin")], &|p| p.to_path_buf()).unwrap();
        let pieces = capture::pieces(&super::super::files::extents(&c), 1 << 20);
        let srcs = c.sources.clone();
        let open: Opener = Arc::new(move |i| {
            let (_, p) = srcs.iter().find(|(n, _)| *n as usize + 1 == i).ok_or("no such file")?;
            Ok(Box::new(super::super::files::FileDev::open(p)?) as Box<dyn Device>)
        });
        let path = dir.join("F.dsb");
        let m = Manifest {
            format: "DSB 1.0".into(), tool: TOOL.into(), created: 0, kind: "files".into(), description: String::new(), tags: vec![],
            source: super::super::manifest::SourceDisk::default(), partitions: vec![], disk_ranges: vec![], method: "files".into(),
            compression: Compression::RECOMMENDED, encryption: "none".into(), chunk_size: 1 << 20, mode: "test".into(), files: c.entries.clone(),
            file_roots: vec![], limitations: vec![], plan_hash: capture::plan_hash(&pieces),
        };
        let job = Job {
            path: &path, split: 0, secrets: None, manifest: m, pieces,
            perf: Performance { chunk_size: 1 << 20, workers: 2, readers: 1, window: 4, background: false, on_error: "stop".into() },
            open, stats: Arc::new(Stats::default()), cancel: &AtomicBool::new(false),
        };
        backup(job, &mut |_, _, _| {}).unwrap().0.publish().unwrap();
        let record = dir.join("F.dsb.verify");
        engine::restore_test_run(&mut Archive::open(&path).unwrap(), &dir).unwrap();
        let text = std::fs::read_to_string(&record).unwrap();
        assert!(text.contains("restore-test") && text.contains("passed"), "{text}");
        let (_, at) = places(&path, None)[0];
        flip(&path, at);
        engine::restore_test_run(&mut Archive::open(&path).unwrap(), &dir).unwrap_err();
        assert!(std::fs::read_to_string(&record).unwrap().contains("failed"));
        // And not at all when what it finds could not be kept.
        flip(&path, at);
        read_only(&record, true);
        let e = engine::restore_test_run(&mut Archive::open(&path).unwrap(), &dir).unwrap_err();
        read_only(&record, false);
        assert!(e.contains("cannot be saved"), "{e}");
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn the_engine_finds_an_interrupted_backup_under_either_ending() {
        let dir = tmpdir("endings");
        let partial = dir.join("X.dsb.partial");
        assert_eq!(engine::unfinished_file(&partial), partial, "nothing there yet");
        std::fs::write(dir.join("X.dsb.unverified"), b"x").unwrap();
        assert_eq!(engine::unfinished_file(&partial), dir.join("X.dsb.unverified"));
        let _ = std::fs::remove_dir_all(dir);
    }

    // ------------------------------------------------ a new backup

    /// A new backup as the engine runs it, up to the point it becomes a finished one.
    fn new_backup(verify: &str, source_changes_before_read_back: bool) -> (Fixture, Result<(), String>) {
        let f = fixture(false, 0);
        let path = f.made.dir.join("N.dsb");
        let job = Job {
            path: &path,
            split: 0,
            secrets: None,
            manifest: f.manifest.clone(),
            pieces: f.pieces.clone(),
            perf: perf(),
            open: healthy(&f),
            stats: Arc::new(Stats::default()),
            cancel: &AtomicBool::new(false),
        };
        let (sealed, results) = backup(job, &mut |_, _, _| {}).unwrap();
        // Nothing is a finished backup before it has been verified.
        assert!(!path.exists() && Archive::open(sealed.first_part()).unwrap().trailer.is_none());
        if source_changes_before_read_back {
            f.disk.write_at(2 * MIB, &[0x55; 4096]).unwrap();
        }
        let req: engine::BackupRequest = serde_json::from_value(serde_json::json!({
            "kind": "disk", "source": null, "files": [], "files_live": "", "destination": path.display().to_string(), "split_mb": 0,
            "description": "", "tags": [], "compression": { "algorithm": "lz4", "level": 0, "skip_random": true }, "password": null,
            "recovery_key": null, "perf_mode": "auto", "perf": null, "on_error": "stop", "verify": verify, "restore_test": false,
            "restore_test_folder": null,
        }))
        .unwrap();
        let r = engine::verify_then_publish(sealed, &req, None, vec![], &f.pieces, &healthy(&f), &results, Box::new(())).map(drop);
        let mut f = f;
        f.made.path = path;
        (f, r)
    }

    #[test]
    fn a_new_backup_is_restorable_only_if_every_chunk_was_checked() {
        for (verify, allowed) in [("chunks", true), ("readback", true), ("structure", false), ("none", false)] {
            let (f, r) = new_backup(verify, false);
            r.unwrap_or_else(|e| panic!("{verify}: {e}"));
            assert!(f.made.path.exists(), "{verify}");
            assert_eq!(gate(&f.made.path, None).is_ok(), allowed, "{verify}");
            // A backup that was not fully checked can be, later.
            check(&f.made.path, None, Check::Chunks).unwrap();
            gate(&f.made.path, None).unwrap();
        }
    }

    #[test]
    fn a_new_backup_that_fails_verification_never_becomes_a_finished_one() {
        let (f, r) = new_backup("readback", true);
        r.unwrap_err();
        let partial = PathBuf::from(format!("{}.unverified", f.made.path.display()));
        assert!(!f.made.path.exists() && partial.exists());
        assert!(Archive::open(&partial).unwrap().trailer.is_none(), "older versions must find it incomplete");
        refused(gate(&partial, None), "read-back", "the failure is kept and shown");
    }
}

// ---------------------------------------------------------------- stops and resumes

/// A backup stopped, or its destination refusing, at places a running program does not
/// choose.
#[cfg(windows)]
mod stops {
    use super::super::archive::Completeness;
    use super::super::{engine, verification};
    use super::*;
    use std::path::{Path, PathBuf};

    fn read_only(path: &Path, on: bool) {
        let mut p = std::fs::metadata(path).unwrap().permissions();
        p.set_readonly(on);
        std::fs::set_permissions(path, p).unwrap();
    }

    /// The names in the folder that belong to the archive `of`, sorted.
    fn names(dir: &Path, of: &str) -> Vec<String> {
        let mut n: Vec<String> = std::fs::read_dir(dir).unwrap().map(|e| e.unwrap().file_name().to_string_lossy().to_string()).filter(|n| n.starts_with(of)).collect();
        n.sort();
        n
    }

    fn contents(dir: &Path, of: &str) -> Vec<(String, Vec<u8>)> {
        names(dir, of).into_iter().map(|n| (n.clone(), std::fs::read(dir.join(n)).unwrap())).collect()
    }

    /// `interrupt`, but cut at any byte of the stream.
    fn cut(f: &Fixture, end: u64) -> PathBuf {
        let parts = Archive::open(&f.made.path).unwrap().paths();
        for p in &parts {
            std::fs::rename(p, format!("{}.partial", p.display())).unwrap();
        }
        let first = PathBuf::from(format!("{}.partial", f.made.path.display()));
        archive::truncate_partial(&Archive::open(&first).unwrap(), end).unwrap();
        first
    }

    fn whole_job<'a>(f: &Fixture, path: &'a Path, split: u64, open: Opener, cancel: &'a AtomicBool) -> Job<'a> {
        Job {
            path,
            split,
            secrets: f.password.map(|p| Secrets { password: Some(Zeroizing::new(p.into())), recovery: None, kdf: Kdf::TEST }),
            manifest: f.manifest.clone(),
            pieces: f.pieces.clone(),
            perf: perf(),
            open,
            stats: Arc::new(Stats::default()),
            cancel,
        }
    }

    #[test]
    fn a_backup_cut_off_at_any_byte_can_be_continued() {
        for (name, f) in variants() {
            let (idx, t) = {
                let mut a = Archive::open(&f.made.path).unwrap();
                if let Some(p) = f.password {
                    a.unlock_password(p).unwrap();
                }
                (a.index().unwrap(), a.trailer.clone().unwrap())
            };
            let record = format::RECORD as u64;
            let mut ends = vec![idx[0].at, idx[2].at + 9, idx[2].at + record + 100, idx.last().unwrap().at + 1, t.index_at + 5, t.results_at + 5, t.stream_len - 3];
            if name == "split" {
                let split = archive::MIN_SPLIT;
                ends.extend([split - 1, split, split + 1, 2 * split - 1, 2 * split]);
            }
            for end in ends {
                let what = format!("{name} cut at {end}");
                let partial = cut(&f, end);
                let mut a = Archive::open(&partial).unwrap();
                assert!(verification::restorable(&mut a).is_err(), "{what}");
                drop(a);
                finish(&f, &partial, healthy(&f), &AtomicBool::new(false)).unwrap_or_else(|e| panic!("{what}: {e}"));
                assert_holds_the_source(&f, &what);
            }
        }
    }

    /// Power lost just as a new part was made: the file is there, its header is not.
    #[test]
    fn a_new_part_that_never_got_its_header_does_not_stop_the_continuation() {
        for (what, junk) in [("empty", vec![]), ("short", vec![0u8; 10]), ("zeros", vec![0u8; 4096])] {
            let f = fixture(false, archive::MIN_SPLIT);
            let partial = cut(&f, archive::MIN_SPLIT);
            std::fs::write(f.made.dir.join("B.dsb.002.partial"), junk).unwrap();
            finish(&f, &partial, healthy(&f), &AtomicBool::new(false)).unwrap_or_else(|e| panic!("{what}: {e}"));
            assert_holds_the_source(&f, what);
        }
    }

    /// The same, where the cut back goes further than the last part that was full: the
    /// index and results alone can fill parts, and they are written again.
    #[test]
    fn a_part_without_a_header_further_on_does_not_stop_the_continuation_either() {
        let f = fixture(false, archive::MIN_SPLIT);
        let partial = cut(&f, archive::MIN_SPLIT);
        std::fs::write(f.made.dir.join("B.dsb.003.unverified"), b"").unwrap();
        finish(&f, &partial, healthy(&f), &AtomicBool::new(false)).unwrap();
        assert_holds_the_source(&f, "a stillborn third part");
    }

    /// The cut back before continuing fails on one part: nothing may be left unusable.
    #[test]
    fn a_cut_back_that_fails_half_way_leaves_a_backup_that_can_still_be_continued() {
        let f = fixture(false, archive::MIN_SPLIT);
        let partial = interrupt(&f, Stopped::Trailer);
        let parts = Archive::open(&partial).unwrap().paths();
        assert!(parts.len() > 2);
        // Another program holds the last part, so it cannot be removed.
        let held = hold(parts.last().unwrap());
        archive::truncate_partial(&Archive::open(&partial).unwrap(), archive::MIN_SPLIT + 100).unwrap_err();
        drop(held);
        let a = Archive::open(&partial).unwrap();
        assert!(a.missing_parts.is_empty() && a.problems.is_empty(), "{:?}", a.problems);
        drop(a);
        finish(&f, &partial, healthy(&f), &AtomicBool::new(false)).unwrap();
        assert_holds_the_source(&f, "after the failed cut");
    }

    #[test]
    fn a_destination_that_cannot_be_written_changes_nothing_and_continues_later() {
        for (name, f) in variants() {
            for at in STOPPED {
                let what = format!("{name} {at:?}");
                let partial = interrupt(&f, at);
                let parts = Archive::open(&partial).unwrap().paths();
                parts.iter().for_each(|p| read_only(p, true));
                let base = f.made.path.file_name().unwrap().to_str().unwrap();
                let before: Vec<Vec<u8>> = contents(&f.made.dir, base).into_iter().map(|x| x.1).collect();
                finish(&f, &partial, healthy(&f), &AtomicBool::new(false)).expect_err(&what);
                assert!(!f.made.path.exists(), "{what}");
                let after: Vec<Vec<u8>> = contents(&f.made.dir, base).into_iter().map(|x| x.1).collect();
                assert!(before == after, "{what}: something was changed");
                for n in names(&f.made.dir, base) {
                    if n.ends_with(".partial") || n.ends_with(".unverified") {
                        read_only(&f.made.dir.join(n), false);
                    }
                }
                let again = engine::unfinished_file(&partial);
                finish(&f, &again, healthy(&f), &AtomicBool::new(false)).unwrap_or_else(|e| panic!("{what}: {e}"));
                assert_holds_the_source(&f, &what);
            }
        }
    }

    /// Another program holds a file: it can be read and written, not renamed or removed.
    fn hold(path: &Path) -> std::fs::File {
        use std::os::windows::fs::OpenOptionsExt;
        std::fs::OpenOptions::new().read(true).share_mode(1 | 2).open(path).unwrap()
    }

    /// The renames that finish a split archive, stopped part way: one file is held.
    #[test]
    fn a_publication_stopped_between_parts_can_be_finished() {
        for encrypted in [false, true] {
            for blocked in ["N.dsb", "N.dsb.002"] {
                let what = format!("encrypted {encrypted}, blocked at {blocked}");
                let mut f = fixture(encrypted, archive::MIN_SPLIT);
                let path = f.made.dir.join("N.dsb");
                let cancel = AtomicBool::new(false);
                let (sealed, _) = backup(whole_job(&f, &path, archive::MIN_SPLIT, healthy(&f), &cancel), &mut |_, _, _| {}).unwrap();
                let held = hold(&f.made.dir.join(format!("{blocked}.unverified")));
                sealed.publish().expect_err(&what);
                drop(held);
                // The first part is renamed last, so it is unfinished while others are not.
                assert!(!path.exists() && f.made.dir.join("N.dsb.003").exists(), "{what}: {:?}", names(&f.made.dir, "N.dsb"));
                // The name the journal holds.
                let partial = engine::unfinished_file(&f.made.dir.join("N.dsb.partial"));
                let mut a = Archive::open(&partial).unwrap_or_else(|e| panic!("{what}: {e}"));
                assert!(a.partial && a.missing_parts.is_empty(), "{what}: {:?}", a.problems);
                if let Some(p) = f.password {
                    a.unlock_password(p).unwrap();
                }
                assert!(verification::restorable(&mut a).is_err(), "{what}");
                drop(a);
                finish(&f, &partial, healthy(&f), &AtomicBool::new(false)).unwrap_or_else(|e| panic!("{what}: {e}"));
                f.made.path = path;
                assert_holds_the_source(&f, &what);
                assert!(names(&f.made.dir, "N.dsb").iter().all(|n| !n.ends_with(".partial") && !n.ends_with(".unverified")), "{what}");
                assert_eq!(Archive::open(&f.made.path).unwrap().completeness, Completeness::Complete, "{what}");
            }
        }
    }

    #[test]
    fn deleting_a_backup_stopped_between_renames_leaves_none_of_it() {
        let f = fixture(false, archive::MIN_SPLIT);
        let path = f.made.dir.join("N.dsb");
        let cancel = AtomicBool::new(false);
        let (sealed, _) = backup(whole_job(&f, &path, archive::MIN_SPLIT, healthy(&f), &cancel), &mut |_, _, _| {}).unwrap();
        let held = hold(&f.made.dir.join("N.dsb.unverified"));
        sealed.publish().unwrap_err();
        drop(held);
        assert!(f.made.dir.join("N.dsb.002").exists());
        engine::delete_unfinished(&f.made.dir.join("N.dsb.partial")).unwrap();
        assert_eq!(names(&f.made.dir, "N.dsb"), Vec::<String>::new());
    }

    #[test]
    fn publishing_never_replaces_a_file_that_has_a_part_name() {
        let f = fixture(false, archive::MIN_SPLIT);
        let path = f.made.dir.join("N.dsb");
        let cancel = AtomicBool::new(false);
        let (sealed, _) = backup(whole_job(&f, &path, archive::MIN_SPLIT, healthy(&f), &cancel), &mut |_, _, _| {}).unwrap();
        let other = f.made.dir.join("N.dsb.002");
        std::fs::write(&other, b"not this backup's").unwrap();
        sealed.publish().unwrap_err();
        assert_eq!(std::fs::read(&other).unwrap(), b"not this backup's");
        assert!(!path.exists());
    }

    /// An older version continues anything named `.partial`, and leaves it restorable
    /// before it is verified.
    #[test]
    fn nothing_unfinished_is_left_under_a_name_an_older_version_would_continue() {
        for (name, f) in variants() {
            let path = f.made.dir.join("N.dsb");
            let cancel = AtomicBool::new(false);
            let split = if name == "split" { archive::MIN_SPLIT } else { 0 };
            let failing = failing_after(&f.disk, f.pieces.len() as u64 / 2);
            assert!(backup(whole_job(&f, &path, split, failing, &cancel), &mut |_, _, _| {}).is_err(), "{name}");
            let left = names(&f.made.dir, "N.dsb");
            assert!(!left.is_empty() && left.iter().all(|n| n.ends_with(".unverified")), "{name}: {left:?}");

            // One an older version left as `.partial` is renamed as soon as it is continued,
            // whether or not that succeeds.
            let partial = interrupt(&f, Stopped::Midway);
            finish(&f, &partial, failing_after(&f.disk, 3), &AtomicBool::new(false)).expect_err(name);
            let base = f.made.path.file_name().unwrap().to_str().unwrap();
            let left = names(&f.made.dir, base);
            assert!(left.iter().all(|n| !n.ends_with(".partial")), "{name}: {left:?}");
            finish(&f, &engine::unfinished_file(&partial), healthy(&f), &AtomicBool::new(false)).unwrap_or_else(|e| panic!("{name}: {e}"));
            assert_holds_the_source(&f, name);
        }
    }
}

// ---------------------------------------------------------------- salvage

mod salvaging {
    use super::super::manifest::{Manifest, SourceDisk};
    use super::super::{files, salvage};
    use super::*;
    use std::path::Path;

    fn unlocked(path: &Path, password: Option<&str>) -> Archive {
        let mut a = Archive::open(path).unwrap();
        if let Some(p) = password {
            a.unlock_password(p).unwrap();
        }
        a
    }

    fn run(path: &Path, password: Option<&str>, to: &Path) -> Result<salvage::Salvaged, String> {
        salvage::salvage(&mut unlocked(path, password), to, &AtomicBool::new(false), &mut |_, _| {})
    }

    fn image(s: &salvage::Salvaged) -> Vec<u8> {
        std::fs::read(s.folder.join("disk.img")).unwrap()
    }

    fn bytes_of(path: &Path) -> Vec<Vec<u8>> {
        Archive::open(path).unwrap().paths().iter().map(|p| std::fs::read(p).unwrap()).collect()
    }

    #[test]
    fn an_interrupted_backup_gives_back_what_it_holds_without_being_changed() {
        for (name, f) in variants() {
            let partial = interrupt(&f, Stopped::Chunks);
            let before = bytes_of(&partial);
            let out = f.made.dir.join("out");
            std::fs::create_dir(&out).unwrap();
            let s = run(&partial, f.password, &out).unwrap_or_else(|e| panic!("{name}: {e}"));
            assert!(s.folder.starts_with(&out) && s.folder.file_name().unwrap().to_string_lossy().starts_with("SALVAGED-UNVERIFIED"), "{name}: {:?}", s.folder);
            assert!(image(&s) == f.disk.snapshot(), "{name}: every chunk was written, so the image is the disk");
            assert_eq!(s.missing, None, "{name}: without an index it cannot be told what is missing");
            assert!(std::fs::read_to_string(s.folder.join("SALVAGE-REPORT.txt")).unwrap().contains("UNVERIFIED"), "{name}");
            assert_eq!(bytes_of(&partial), before, "{name}: salvage changed the archive");
            // A second salvage does not write over the first.
            assert_ne!(run(&partial, f.password, &out).unwrap().folder, s.folder, "{name}");
        }
    }

    #[test]
    fn a_damaged_chunk_or_record_header_costs_only_that_chunk() {
        for (what, inside) in [("payload", format::RECORD as u64 + 40), ("record header", 9)] {
            for encrypted in [false, true] {
                let f = fixture(encrypted, 0);
                let idx = unlocked(&f.made.path, f.password).index().unwrap();
                let lost = idx[3];
                let mut data = std::fs::read(&f.made.path).unwrap();
                data[(lost.at + inside) as usize] ^= 0x20;
                std::fs::write(&f.made.path, data).unwrap();
                let out = f.made.dir.join("out");
                std::fs::create_dir(&out).unwrap();
                let s = run(&f.made.path, f.password, &out).unwrap_or_else(|e| panic!("{what}: {e}"));
                assert_eq!((s.chunks, s.missing), (idx.len() as u64 - 1, Some(1)), "{what}");
                let mut want = f.disk.snapshot();
                let at = lost.prelude.source as usize;
                want[at..at + lost.prelude.length as usize].fill(0);
                assert!(image(&s) == want, "{what}: everything but the lost chunk");
            }
        }
    }

    #[test]
    fn a_missing_part_costs_only_what_was_in_it() {
        let f = fixture(false, archive::MIN_SPLIT);
        let mut a = unlocked(&f.made.path, None);
        let idx = a.index().unwrap();
        let second = a.paths()[1].clone();
        assert!(a.paths().len() > 3);
        drop(a);
        // The second part holds the logical bytes [split, 2 * split).
        let split = archive::MIN_SPLIT;
        let lost = idx.iter().filter(|e| e.at + u64::from(e.record_len) > split && e.at < 2 * split).count() as u64;
        assert!(lost > 0);
        std::fs::rename(&second, f.made.dir.join("elsewhere")).unwrap();
        let s = run(&f.made.path, None, &f.made.dir).unwrap();
        assert_eq!((s.chunks, s.missing), (idx.len() as u64 - lost, Some(lost)));
        assert!(s.notes.iter().any(|n| n.contains("missing")), "{:?}", s.notes);
    }

    /// Files inside a disk image are not examined, so the report must not say none is
    /// incomplete; without the manifest it is not known what there was.
    #[test]
    fn the_report_does_not_say_no_file_is_incomplete_when_it_cannot_tell() {
        for (what, want) in [("chunk", "Incomplete files: not checked"), ("manifest", "Incomplete files: cannot be told")] {
            let f = fixture(false, 0);
            let mut a = unlocked(&f.made.path, None);
            let at = if what == "chunk" { a.index().unwrap()[3].at } else { a.header.len() as u64 };
            drop(a);
            let mut data = std::fs::read(&f.made.path).unwrap();
            data[(at + format::RECORD as u64 + 40) as usize] ^= 0x20;
            std::fs::write(&f.made.path, data).unwrap();
            let s = run(&f.made.path, None, &f.made.dir).unwrap_or_else(|e| panic!("{what}: {e}"));
            let report = std::fs::read_to_string(s.folder.join("SALVAGE-REPORT.txt")).unwrap();
            assert!(report.contains(want), "{what}: {report}");
        }
    }

    #[test]
    fn salvage_writes_only_into_a_folder_and_needs_the_password() {
        let f = fixture(true, 0);
        let partial = interrupt(&f, Stopped::Midway);
        let locked = salvage::salvage(&mut Archive::open(&partial).unwrap(), &f.made.dir, &AtomicBool::new(false), &mut |_, _| {});
        assert!(locked.unwrap_err().contains("password"));
        // Not a folder: a file, a device, nothing.
        for to in [partial.clone(), std::path::PathBuf::from(r"\\.\PhysicalDrive4094"), f.made.dir.join("absent")] {
            assert!(run(&partial, f.password, &to).unwrap_err().contains("folder"), "{to:?}");
        }
        let cancelled = salvage::salvage(&mut unlocked(&partial, f.password), &f.made.dir, &AtomicBool::new(true), &mut |_, _| {});
        assert!(cancelled.unwrap_err().contains("Cancelled"));
        let s = run(&partial, f.password, &f.made.dir).unwrap();
        assert_eq!(s.chunks, f.pieces.len() as u64 / 2);
    }

    /// A files archive of the given roots, its entries listed under the names `listed` gives.
    fn files_archive(dir: &Path, roots: &[std::path::PathBuf], listed: &dyn Fn(&str) -> String) -> std::path::PathBuf {
        let mut c = files::collect(roots, &|p| p.to_path_buf()).unwrap();
        for e in &mut c.entries {
            e.path = listed(&e.path);
        }
        let chunk = 1 << 20;
        let pieces = capture::pieces(&files::extents(&c), chunk);
        let srcs = c.sources.clone();
        let open: Opener = Arc::new(move |i| {
            let (_, p) = srcs.iter().find(|(n, _)| *n as usize + 1 == i).ok_or("no such file")?;
            Ok(Box::new(files::FileDev::open(p)?) as Box<dyn Device>)
        });
        let path = dir.join("files.dsb");
        let m = Manifest {
            format: "DSB 1.0".into(), tool: TOOL.into(), created: 0, kind: "files".into(), description: String::new(), tags: vec![],
            source: SourceDisk::default(), partitions: vec![], disk_ranges: vec![], method: "files".into(), compression: Compression::RECOMMENDED,
            encryption: "none".into(), chunk_size: chunk as u32, mode: "test".into(), files: c.entries.clone(), file_roots: vec![],
            limitations: vec![], plan_hash: capture::plan_hash(&pieces),
        };
        let job = Job {
            path: &path, split: 0, secrets: None, manifest: m, pieces,
            perf: Performance { chunk_size: chunk as u32, workers: 2, readers: 1, window: 4, background: false, on_error: "stop".into() },
            open, stats: Arc::new(Stats::default()), cancel: &AtomicBool::new(false),
        };
        backup(job, &mut |_, _, _| {}).unwrap().0.publish().unwrap();
        path
    }

    /// Every file under `dir`, by what it holds.
    fn contents(dir: &Path, into: &mut Vec<Vec<u8>>) {
        for e in std::fs::read_dir(dir).unwrap().flatten() {
            if e.path().is_dir() {
                contents(&e.path(), into);
            } else {
                into.push(std::fs::read(e.path()).unwrap());
            }
        }
        into.sort();
    }

    #[test]
    fn two_chosen_folders_whose_names_differ_only_in_case_stay_apart() {
        let dir = tmpdir("salvage-case-roots");
        let (one, two) = (dir.join("one").join("Docs"), dir.join("two").join("docs"));
        std::fs::create_dir_all(&one).unwrap();
        std::fs::create_dir_all(&two).unwrap();
        std::fs::write(one.join("a.txt"), b"first").unwrap();
        std::fs::write(two.join("a.txt"), b"second").unwrap();
        let c = files::collect(&[one, two], &|p| p.to_path_buf()).unwrap();
        let names: Vec<String> = c.entries.iter().map(|e| e.path.to_lowercase()).collect();
        let distinct: std::collections::HashSet<&String> = names.iter().collect();
        assert_eq!(distinct.len(), names.len(), "{names:?}");
        let _ = std::fs::remove_dir_all(dir);
    }

    /// An archive can hold two names Windows takes as one: from a folder marked
    /// case-sensitive, or an archive made before the chosen folders were told apart.
    #[test]
    fn salvaged_files_with_the_same_name_are_never_written_into_each_other() {
        let dir = tmpdir("salvage-same-name");
        let root = dir.join("Docs");
        std::fs::create_dir_all(&root).unwrap();
        std::fs::write(root.join("a.txt"), b"first").unwrap();
        std::fs::write(root.join("b.txt"), b"other").unwrap();
        std::fs::write(root.join("c.txt"), b"").unwrap();
        std::fs::write(root.join("d.txt"), b"").unwrap();
        // Listed as a case-sensitive folder would give them: b.txt as A.TXT, d.txt as C.TXT.
        let path = files_archive(&dir, &[root], &|p| p.replace("b.txt", "A.TXT").replace("d.txt", "C.TXT"));
        let out = dir.join("out");
        std::fs::create_dir(&out).unwrap();
        let s = run(&path, None, &out).unwrap();
        let mut got = Vec::new();
        contents(&s.folder.join("files"), &mut got);
        assert_eq!(got, [b"".to_vec(), b"".to_vec(), b"first".to_vec(), b"other".to_vec()]);
        assert!(s.incomplete.is_empty(), "{:?}", s.incomplete);
        let report = std::fs::read_to_string(s.folder.join("SALVAGE-REPORT.txt")).unwrap();
        assert!(report.contains("Docs/A.TXT") && report.contains("Docs/C.TXT"), "{report}");
        let _ = std::fs::remove_dir_all(dir);
    }

    /// A drive that will not give back a sector of the archive: everything that does not
    /// touch it still comes out.
    #[test]
    fn salvage_goes_on_past_a_part_of_the_archive_that_cannot_be_read() {
        for (name, f) in variants() {
            let partial = interrupt(&f, Stopped::Chunks);
            let records: Vec<(u64, u32)> = {
                let mut a = unlocked(&partial, f.password);
                let len = a.logical_len;
                a.scan(len, &mut |_, _| {}, &|| false, false).unwrap().chunk_records.iter().map(|r| (r.1, r.2)).collect()
            };
            // The sector in one chunk's data, and the one where another's header starts.
            let record = super::super::format::RECORD as u64;
            for (what, at) in [("data", records[1].0 + record + 10), ("header", records[records.len() / 2].0)] {
                let bad = at / 512 * 512;
                let outside = records.iter().filter(|(start, length)| !(*start < bad + 512 && bad < start + record + u64::from(*length))).count() as u64;
                assert!(outside < records.len() as u64 && outside + 16 > records.len() as u64, "{name} {what}: {outside}");
                let out = f.made.dir.join(format!("out-{what}"));
                std::fs::create_dir(&out).unwrap();
                let mut a = unlocked(&partial, f.password);
                archive::fail_reads(vec![(bad, 512)]);
                let s = salvage::salvage(&mut a, &out, &AtomicBool::new(false), &mut |_, _| {});
                archive::fail_reads(Vec::new());
                let s = s.unwrap_or_else(|e| panic!("{name} {what}: {e}"));
                assert_eq!(s.chunks, outside, "{name} {what}: only what touches the sector is lost");
                assert!(s.damaged > 0, "{name} {what}");
                let report = std::fs::read_to_string(s.folder.join("SALVAGE-REPORT.txt")).unwrap();
                assert!(report.contains("could not be read"), "{name} {what}: {report}");
            }
        }
    }

    #[test]
    fn an_interrupted_file_backup_gives_back_whole_files_and_names_the_others() {
        let dir = tmpdir("salvage-files");
        let root = dir.join("Docs");
        std::fs::create_dir_all(root.join("sub")).unwrap();
        std::fs::write(root.join("a.txt"), b"hello").unwrap();
        std::fs::write(root.join("sub").join("big.bin"), vec![7u8; 3 << 20]).unwrap();
        std::fs::write(root.join("sub").join("empty.txt"), b"").unwrap();
        let c = files::collect(&[root.clone()], &|p| p.to_path_buf()).unwrap();
        let chunk = 1 << 20;
        let pieces = capture::pieces(&files::extents(&c), chunk);
        let srcs = c.sources.clone();
        let open: Opener = Arc::new(move |i| {
            let (_, p) = srcs.iter().find(|(n, _)| *n as usize + 1 == i).ok_or("no such file")?;
            Ok(Box::new(files::FileDev::open(p)?) as Box<dyn Device>)
        });
        let path = dir.join("files.dsb");
        let m = Manifest {
            format: "DSB 1.0".into(), tool: TOOL.into(), created: 0, kind: "files".into(), description: String::new(), tags: vec![],
            source: SourceDisk::default(), partitions: vec![], disk_ranges: vec![], method: "files".into(), compression: Compression::RECOMMENDED,
            encryption: "none".into(), chunk_size: chunk as u32, mode: "test".into(), files: c.entries.clone(), file_roots: vec![],
            limitations: vec![], plan_hash: capture::plan_hash(&pieces),
        };
        let job = Job {
            path: &path, split: 0, secrets: None, manifest: m, pieces,
            perf: Performance { chunk_size: chunk as u32, workers: 2, readers: 1, window: 4, background: false, on_error: "stop".into() },
            open, stats: Arc::new(Stats::default()), cancel: &AtomicBool::new(false),
        };
        backup(job, &mut |_, _, _| {}).unwrap().0.publish().unwrap();
        // Stopped before big.bin's last chunk.
        let mut a = Archive::open(&path).unwrap();
        let end = a.index().unwrap().iter().filter(|e| e.prelude.length == chunk as u32).map(|e| e.at).max().unwrap();
        drop(a);
        std::fs::rename(&path, dir.join("files.dsb.partial")).unwrap();
        let partial = dir.join("files.dsb.partial");
        archive::truncate_partial(&Archive::open(&partial).unwrap(), end).unwrap();
        let out = dir.join("out");
        std::fs::create_dir(&out).unwrap();
        let s = run(&partial, None, &out).unwrap();
        let got = s.folder.join("files").join("Docs");
        assert_eq!(std::fs::read(got.join("a.txt")).unwrap(), b"hello");
        assert!(got.join("sub").join("empty.txt").exists());
        assert!(!got.join("sub").join("big.bin").exists(), "an incomplete file must not look whole");
        assert!(got.join("sub").join("big.bin.INCOMPLETE").exists());
        assert_eq!(s.incomplete, vec!["Docs/sub/big.bin".to_string()]);
        let report = std::fs::read_to_string(s.folder.join("SALVAGE-REPORT.txt")).unwrap();
        assert!(report.contains("Incomplete files: Docs/sub/big.bin"), "{report}");
        let _ = std::fs::remove_dir_all(dir);
    }
}

// ---------------------------------------------------------------- older versions
//
// An older version's "Continue backup" takes any `.partial` archive, and on one that
// already holds an index it fails its final check but leaves a trailer behind, which its
// restore accepts. A backup that got as far as verification must not be left where it
// can do that.
mod older_versions {
    use super::super::archive::Completeness;
    use super::super::{salvage, verification};
    use super::*;

    /// A new backup that has been written but has not passed anything yet, and is left so.
    fn not_passed(encrypted: bool, split: u64) -> (Fixture, std::path::PathBuf) {
        let f = fixture(encrypted, split);
        let path = f.made.dir.join("N.dsb");
        let job = Job {
            path: &path,
            split,
            secrets: f.password.map(|p| Secrets { password: Some(Zeroizing::new(p.into())), recovery: None, kdf: Kdf::TEST }),
            manifest: f.manifest.clone(),
            pieces: f.pieces.clone(),
            perf: perf(),
            open: healthy(&f),
            stats: Arc::new(Stats::default()),
            cancel: &AtomicBool::new(false),
        };
        let first = backup(job, &mut |_, _, _| {}).unwrap().0.first_part().to_path_buf();
        (f, first)
    }

    fn names(dir: &std::path::Path, of: &str) -> Vec<String> {
        let mut n: Vec<String> = std::fs::read_dir(dir).unwrap().map(|e| e.unwrap().file_name().to_string_lossy().to_string()).filter(|n| n.starts_with(of)).collect();
        n.sort();
        n
    }

    #[test]
    fn a_backup_that_did_not_pass_is_not_left_where_an_older_version_would_continue_it() {
        for (what, encrypted, split) in [("plain", false, 0), ("encrypted", true, 0), ("split", false, archive::MIN_SPLIT)] {
            let (f, first) = not_passed(encrypted, split);
            let left = names(&f.made.dir, "N.dsb");
            assert!(!left.is_empty() && left.iter().all(|n| n.ends_with(".unverified")), "{what}: {left:?}");
            assert_eq!(first, f.made.dir.join("N.dsb.unverified"), "{what}");
            let mut a = Archive::open(&first).unwrap_or_else(|e| panic!("{what}: {e}"));
            assert!(a.partial && a.completeness == Completeness::Incomplete && a.missing_parts.is_empty(), "{what}");
            assert_eq!(a.paths().len(), left.len(), "{what}");
            if let Some(p) = f.password {
                a.unlock_password(p).unwrap();
            }
            assert!(verification::restorable(&mut a).is_err(), "{what}");
            // Its data stays reachable.
            let s = salvage::salvage(&mut a, &f.made.dir, &AtomicBool::new(false), &mut |_, _| {}).unwrap();
            assert_eq!(s.chunks, f.pieces.len() as u64, "{what}");
            drop(a);
            // And this version can finish it.
            let finals = finish(&f, &first, healthy(&f), &AtomicBool::new(false)).unwrap_or_else(|e| panic!("{what}: {e}"));
            assert_eq!(finals[0], f.made.dir.join("N.dsb"), "{what}");
            assert!(names(&f.made.dir, "N.dsb").iter().all(|n| !n.ends_with(".unverified") && !n.ends_with(".partial")), "{what}");
            assert_eq!(Archive::open(&finals[0]).unwrap().completeness, Completeness::Complete, "{what}");
        }
    }

    /// A stop between the renames of a split archive must not make parts look missing.
    #[test]
    fn a_split_archive_stopped_while_being_renamed_opens_whole() {
        let (f, first) = not_passed(false, archive::MIN_SPLIT);
        let second = f.made.dir.join("N.dsb.002.unverified");
        std::fs::rename(&second, f.made.dir.join("N.dsb.002.partial")).unwrap();
        for p in [first.clone(), f.made.dir.join("N.dsb.002.partial")] {
            let a = Archive::open(&p).unwrap();
            assert!(a.missing_parts.is_empty() && a.paths().len() > 2, "{p:?}: {:?}", a.missing_parts);
        }
        finish(&f, &first, healthy(&f), &AtomicBool::new(false)).unwrap();
    }

    #[test]
    fn a_publish_that_fails_its_final_check_leaves_no_trailer() {
        let f = fixture(false, 0);
        let path = f.made.dir.join("N.dsb");
        let job = Job {
            path: &path,
            split: 0,
            secrets: None,
            manifest: f.manifest.clone(),
            pieces: f.pieces.clone(),
            perf: perf(),
            open: healthy(&f),
            stats: Arc::new(Stats::default()),
            cancel: &AtomicBool::new(false),
        };
        let sealed = backup(job, &mut |_, _, _| {}).unwrap().0;
        let first = sealed.first_part().to_path_buf();
        let at = sealed.archive().unwrap().index().unwrap()[1].at + format::RECORD as u64 + 9;
        let mut data = std::fs::read(&first).unwrap();
        data[at as usize] ^= 0x20;
        std::fs::write(&first, &data).unwrap();
        sealed.publish().unwrap_err();
        assert!(!path.exists());
        // An older version restores any file whose trailer reads correctly.
        let a = Archive::open(&first).unwrap();
        assert!(a.trailer.is_none() && a.completeness == Completeness::Incomplete);
    }

    #[cfg(windows)]
    #[test]
    fn deleting_an_interrupted_backup_removes_only_its_own_unfinished_files() {
        use super::super::engine;
        let (f, first) = not_passed(false, archive::MIN_SPLIT);
        let mut a = Archive::open(&first).unwrap();
        verification::begin(&a, verification::Check::Chunks).unwrap().record(&a, Err("x")).unwrap();
        a.structure(&mut |_, _| {}, &|| false, false).unwrap_err();
        drop(a);
        let finished = names(&f.made.dir, "B.dsb");
        // The journal still holds the name the backup started with.
        engine::delete_unfinished(&f.made.dir.join("N.dsb.partial")).unwrap();
        assert_eq!(names(&f.made.dir, "N.dsb"), Vec::<String>::new());
        assert_eq!(names(&f.made.dir, "B.dsb"), finished);
        // Never a finished archive, whatever a journal says.
        engine::delete_unfinished(&f.made.path).unwrap();
        assert_eq!(names(&f.made.dir, "B.dsb"), finished);
    }

    /// The restore test runs on the archive before it has its trailer and final name.
    #[cfg(windows)]
    #[test]
    fn a_restore_test_during_a_backup_is_still_recorded_after_publishing() {
        use super::super::engine;
        use super::super::manifest::SourceDisk;
        let dir = tmpdir("test-before-publish");
        std::fs::write(dir.join("a.bin"), vec![3u8; 2 << 20]).unwrap();
        let c = super::super::files::collect(&[dir.join("a.bin")], &|p| p.to_path_buf()).unwrap();
        let pieces = capture::pieces(&super::super::files::extents(&c), 1 << 20);
        let srcs = c.sources.clone();
        let open: Opener = Arc::new(move |i| {
            let (_, p) = srcs.iter().find(|(n, _)| *n as usize + 1 == i).ok_or("no such file")?;
            Ok(Box::new(super::super::files::FileDev::open(p)?) as Box<dyn Device>)
        });
        let path = dir.join("F.dsb");
        let m = Manifest {
            format: "DSB 1.0".into(), tool: TOOL.into(), created: 0, kind: "files".into(), description: String::new(), tags: vec![],
            source: SourceDisk::default(), partitions: vec![], disk_ranges: vec![], method: "files".into(), compression: Compression::RECOMMENDED,
            encryption: "none".into(), chunk_size: 1 << 20, mode: "test".into(), files: c.entries.clone(), file_roots: vec![],
            limitations: vec![], plan_hash: capture::plan_hash(&pieces),
        };
        let job = Job {
            path: &path, split: 0, secrets: None, manifest: m, pieces: pieces.clone(),
            perf: perf(), open: open.clone(), stats: Arc::new(Stats::default()), cancel: &AtomicBool::new(false),
        };
        let (sealed, results) = backup(job, &mut |_, _, _| {}).unwrap();
        let req: engine::BackupRequest = serde_json::from_value(serde_json::json!({
            "kind": "files", "source": null, "files": [], "files_live": "", "destination": path.display().to_string(), "split_mb": 0,
            "description": "", "tags": [], "compression": { "algorithm": "lz4", "level": 0, "skip_random": true }, "password": null,
            "recovery_key": null, "perf_mode": "auto", "perf": null, "on_error": "stop", "verify": "chunks", "restore_test": true,
            "restore_test_folder": dir.display().to_string(),
        }))
        .unwrap();
        engine::verify_then_publish(sealed, &req, None, vec![], &pieces, &open, &results, Box::new(())).map(drop).unwrap();
        let record = std::fs::read_to_string(dir.join("F.dsb.verify")).unwrap();
        assert!(record.contains("restore-test") && record.contains("chunks") && !record.contains("failed"), "{record}");
        verification::restorable(&mut Archive::open(&path).unwrap()).unwrap();
        let _ = std::fs::remove_dir_all(dir);
    }

    #[cfg(windows)]
    #[test]
    fn a_new_backup_never_takes_over_the_name_of_one_that_did_not_pass() {
        let (f, first) = not_passed(false, 0);
        let kept = std::fs::read(&first).unwrap();
        let path = f.made.dir.join("N.dsb");
        let d = super::super::engine::backup_destination(path.display().to_string(), None, vec![], 0);
        assert!(d.exists, "the wizard must not offer a name that is taken");
        let job = Job {
            path: &path,
            split: 0,
            secrets: None,
            manifest: f.manifest.clone(),
            pieces: f.pieces.clone(),
            perf: perf(),
            open: healthy(&f),
            stats: Arc::new(Stats::default()),
            cancel: &AtomicBool::new(false),
        };
        assert!(backup(job, &mut |_, _, _| {}).is_err());
        assert!(std::fs::read(&first).unwrap() == kept, "the earlier one was written over");
    }
}
