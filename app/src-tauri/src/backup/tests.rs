//! End-to-end tests on in-memory disks: a GPT or MBR disk with NTFS, FAT32 and exFAT
//! (made by the app's own formatters) is backed up, the archive checked, and restored
//! onto other disks, which are then validated. Plus the archive's security cases.
use super::archive::{Archive, Completeness, Secrets};
use super::capture::{self, Choice, Opener, Performance, Stats};
use super::codec::Compression;
use super::crypto::Kdf;
use super::manifest::{Manifest, Method, SourceDisk};
use super::restore::{self, Mapping, Scope};
use super::source::{self, Selection};
use super::*;
use crate::storage::device::{Device, Memory};
use crate::storage::fs::{self as sfs, FsKind, Part};
use crate::storage::table::{self, BASIC_DATA};
use std::sync::atomic::AtomicBool;
use zeroize::Zeroizing;

pub(super) const MIB: u64 = 1 << 20;

struct Shared(Arc<dyn Device>);
impl Device for Shared {
    fn read_at(&self, o: u64, b: &mut [u8]) -> std::io::Result<()> {
        self.0.read_at(o, b)
    }
    fn write_at(&self, o: u64, b: &[u8]) -> std::io::Result<()> {
        self.0.write_at(o, b)
    }
    fn flush(&self) -> std::io::Result<()> {
        Ok(())
    }
    fn len(&self) -> u64 {
        self.0.len()
    }
    fn sector(&self) -> u64 {
        self.0.sector()
    }
}

fn format_into(d: &Memory, kind: &str, offset: u64, bytes: u64) {
    // FAT32 needs more clusters than 40 MiB holds with 4 KiB sectors.
    let kind = if kind == "FAT32" && d.sector == 4096 { "exFAT" } else { kind };
    let plan = match kind {
        "NTFS" => crate::ntfs::ntfs(bytes, offset, d.sector, "Test", 0x1234_5678_9ABC_DEF0).unwrap(),
        "exFAT" => crate::fsformat::exfat(bytes, offset, d.sector, "Test", 0xABCD_1234).unwrap(),
        "FAT32" => crate::fsformat::fat32(bytes, offset, d.sector, "TEST", 0xABCD_1234).unwrap(),
        _ => unreachable!(),
    };
    let mut image = d.snapshot();
    let mut cursor = std::io::Cursor::new(&mut image);
    crate::fsformat::write(&mut cursor, offset, &plan).unwrap();
    *d.data.lock().unwrap() = image;
}

const LAYOUT: [(u64, u64, &str); 3] = [(MIB, 24 * MIB, "NTFS"), (25 * MIB, 40 * MIB, "FAT32"), (65 * MIB, 16 * MIB, "exFAT")];

/// A 96 MiB disk with NTFS, FAT32 and exFAT, and some "files": data written into
/// clusters the file systems do not mark as used (so they must NOT come back) and
/// recognisable bytes in the used metadata regions.
pub(super) fn source_disk(gpt: bool, sector: u64) -> Memory {
    let d = Memory::new(96 * MIB, sector);
    if gpt {
        table::build::gpt(&d, &LAYOUT.iter().map(|(o, l, _)| (*o, *l, BASIC_DATA)).collect::<Vec<_>>());
    } else {
        table::build::mbr(&d, &LAYOUT.iter().map(|(o, l, k)| (*o, *l, if *k == "NTFS" || *k == "exFAT" { 0x07 } else { 0x0C })).collect::<Vec<_>>());
    }
    for (o, l, k) in LAYOUT {
        format_into(&d, k, o, l);
    }
    d
}

/// Fills 30..64 MiB (free clusters at the back of the FAT32 partition) with data that
/// does not compress, so archives of this disk are big enough to split.
pub(super) fn add_noise(d: &Memory) {
    let mut x = 0x2545_F491_4F6C_DD1Du64;
    let noise: Vec<u8> = (0..34 * MIB)
        .map(|_| {
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
            x as u8
        })
        .collect();
    d.write_at(30 * MIB, &noise).unwrap();
}

pub(super) fn manifest(d: &dyn Device, t: &table::Table, b: &source::Built, kind: &str, compression: Compression, chunk: u32, pieces: &[capture::Extent]) -> Manifest {
    Manifest {
        format: "DSB 1.0".into(),
        tool: TOOL.into(),
        created: 0,
        kind: kind.into(),
        description: "test".into(),
        tags: vec![],
        source: SourceDisk { size: d.len(), logical_sector: d.sector(), physical_sector: d.sector(), style: format!("{:?}", t.style).to_uppercase(), ..Default::default() },
        partitions: b.parts.clone(),
        disk_ranges: b.disk_ranges.clone(),
        method: "auto".into(),
        compression,
        encryption: "none".into(),
        chunk_size: chunk,
        mode: "test".into(),
        files: vec![],
        file_roots: vec![],
        limitations: b.limitations.clone(),
        plan_hash: capture::plan_hash(pieces),
    }
}

pub(super) fn opener(dev: Arc<dyn Device>) -> Opener {
    Arc::new(move |_| Ok(Box::new(Shared(dev.clone())) as Box<dyn Device>))
}

pub(super) struct Made {
    pub(super) path: std::path::PathBuf,
    pub(super) dir: std::path::PathBuf,
}
impl Drop for Made {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

pub(super) fn tmpdir(name: &str) -> std::path::PathBuf {
    static N: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let d = std::env::temp_dir().join(format!("dsb-test-{}-{name}-{}", std::process::id(), N.fetch_add(1, Relaxed)));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).unwrap();
    d
}

fn make_archive(src: Arc<dyn Device>, whole: bool, choice: Choice, password: Option<&str>, split: u64, compression: Compression) -> (Made, Manifest) {
    let dir = tmpdir("a");
    let path = dir.join("Dewako_Backup_test.dsb");
    let t = table::read_table(src.as_ref()).unwrap();
    let sel = Selection { whole_disk: whole, parts: if whole { vec![] } else { vec![MIB, 65 * MIB] }, excluded: vec![] };
    let b = source::build(src.as_ref(), &t, &sel, choice, true, &[], &|_| "test image".into(), &|_| (String::new(), String::new())).unwrap();
    let chunk = 256 * 1024;
    let pieces = capture::pieces(&b.extents, u64::from(chunk));
    let m = manifest(src.as_ref(), &t, &b, if whole { "disk" } else { "partitions" }, compression, chunk, &pieces);
    let job = Job {
        path: &path,
        split,
        secrets: password.map(|p| Secrets { password: Some(Zeroizing::new(p.into())), recovery: None, kdf: Kdf::TEST }),
        manifest: m.clone(),
        pieces,
        perf: Performance { chunk_size: chunk, workers: 3, readers: 2, window: 8, background: false, on_error: "skip".into() },
        open: opener(src),
        stats: Arc::new(Stats::default()),
        cancel: &AtomicBool::new(false),
    };
    backup(job, &mut |_, _, _| {}).unwrap().0.publish().unwrap();
    (Made { path, dir }, m)
}

fn load(path: &Path, password: Option<&str>) -> (Archive, Manifest, Vec<format::IndexEntry>) {
    let mut a = Archive::open(path).unwrap();
    assert_eq!(a.completeness, Completeness::Complete);
    if let Some(p) = password {
        a.unlock_password(p).unwrap();
    }
    a.structure(&mut |_, _| {}, &|| false, true).unwrap();
    let m: Manifest = serde_json::from_slice(&a.manifest_raw().unwrap()).unwrap();
    let idx = a.index().unwrap();
    (a, m, idx)
}

fn assert_fs(dev: &dyn Device, offset: u64, length: u64, kind: FsKind) -> sfs::FsInfo {
    let info = sfs::analyze(&Part { dev, offset, length }, false, false);
    assert_eq!(info.kind, kind, "at {offset}");
    assert!(!info.has_errors(), "{:?}", info.issues);
    info
}

#[test]
fn full_gpt_disk_backup_and_restore_to_a_larger_disk() {
    let src = source_disk(true, 512);
    let original = src.snapshot();
    let src: Arc<dyn Device> = Arc::new(src);
    let (made, m) = make_archive(src.clone(), true, Choice::Auto, None, 0, Compression::RECOMMENDED);
    assert!(m.partitions.iter().all(|p| p.method == Method::UsedSpace), "{:?}", m.partitions);
    let (mut a, m, idx) = load(&made.path, None);
    // Used space only: far less than the disk.
    let stored: u64 = idx.iter().map(|e| u64::from(e.prelude.length)).sum();
    assert!(stored < 40 * MIB, "{stored}");

    let dest = Memory::new(128 * MIB, 512);
    dest.write_at(0, &vec![0xAA; 128 * MIB as usize]).unwrap();
    let scope = Scope::Disk { new_identity: true };
    let plan = restore::plan(&m, &idx, &scope, dest.len(), 512).unwrap();
    assert!(plan.warnings.iter().any(|w| w.contains("larger")));
    let done = restore::execute(&mut a, &plan, &dest, 0, Some(crate::clone::random_guid()), &mut |_, _| {}, &mut |_| {}, &AtomicBool::new(false)).unwrap();
    assert_eq!(done.table, "Gpt");
    let v = restore::verify(&m, &plan, &dest, &scope, &AtomicBool::new(false), &mut |_, _| {}).unwrap();
    assert!(v.data_mismatches.is_empty() && v.table_ok, "{v:?}");
    assert!(v.filesystems.iter().all(|f| f.2), "{:?}", v.filesystems);
    // The table moved its backup to the new end and got a new identity.
    let t = table::read_table(&dest).unwrap();
    assert!(t.backup_ok && !t.has_errors());
    let t0 = table::read_table(&Memory { data: std::sync::Mutex::new(original.clone()), sector: 512 }).unwrap();
    assert_ne!(t.disk_id, t0.disk_id);
    for (o, l, k) in LAYOUT {
        let info = assert_fs(&dest, o, l, FsKind::from_name(k));
        // The used regions are byte-identical to the source.
        let _ = info;
    }
    // Every byte the archive stored came back exactly.
    let image = dest.snapshot();
    for e in &idx {
        let (s, l) = (e.prelude.source as usize, e.prelude.length as usize);
        if s >= 34 * 512 && s + l <= (96 * MIB - 34 * 512) as usize {
            assert_eq!(image[s..s + l], original[s..s + l], "at {s}");
        }
    }
}

#[test]
fn mbr_disk_sector_by_sector_with_encryption_and_split_parts() {
    let disk = source_disk(false, 512);
    add_noise(&disk);
    let expected = disk.snapshot();
    let src: Arc<dyn Device> = Arc::new(disk);
    let (made, m) = make_archive(src.clone(), true, Choice::EverySector, Some("pass word 1"), 16 * MIB, Compression { algorithm: codec::Algorithm::Lz4, level: 0, skip_random: true });
    assert!(m.partitions.iter().all(|p| p.method == Method::EverySector));
    assert!(made.dir.join("Dewako_Backup_test.dsb.002").exists(), "split into parts");
    // Locked: the manifest is not readable without the password.
    let mut locked = Archive::open(&made.path).unwrap();
    assert!(locked.manifest_raw().is_err());
    assert!(locked.unlock_password("wrong").is_err());
    // Structure can be checked without the password.
    locked.structure(&mut |_, _| {}, &|| false, false).unwrap();
    let (mut a, m, idx) = load(&made.path, Some("pass word 1"));
    let total: u64 = idx.iter().map(|e| u64::from(e.prelude.length)).sum();
    assert_eq!(total, 96 * MIB, "every sector of the disk");
    let dest = Memory::new(96 * MIB, 512);
    let scope = Scope::Disk { new_identity: false };
    let plan = restore::plan(&m, &idx, &scope, dest.len(), 512).unwrap();
    restore::execute(&mut a, &plan, &dest, 0, None, &mut |_, _| {}, &mut |_| {}, &AtomicBool::new(false)).unwrap();
    assert_eq!(dest.snapshot(), expected, "an exact copy");
    let v = restore::verify(&m, &plan, &dest, &scope, &AtomicBool::new(false), &mut |_, _| {}).unwrap();
    assert!(v.table_ok && v.data_mismatches.is_empty() && v.filesystems.iter().all(|f| f.2), "{v:?}");
}

#[test]
fn selected_partitions_into_other_partitions() {
    let src: Arc<dyn Device> = Arc::new(source_disk(true, 512));
    let (made, m) = make_archive(src, false, Choice::UsedSpace, None, 0, Compression::RECOMMENDED);
    assert_eq!(m.kind, "partitions");
    assert_eq!(m.partitions[1].method, Method::Excluded, "FAT32 was not selected");
    let (mut a, m, idx) = load(&made.path, None);
    // Destination: a different layout; NTFS goes 3 MiB further on into a bigger slot.
    let dest = Memory::new(80 * MIB, 512);
    table::build::gpt(&dest, &[(4 * MIB, 30 * MIB, BASIC_DATA), (40 * MIB, 20 * MIB, BASIC_DATA)]);
    let scope = Scope::Partitions { map: vec![Mapping { part: 0, dest_offset: 4 * MIB, dest_length: 30 * MIB }, Mapping { part: 2, dest_offset: 40 * MIB, dest_length: 20 * MIB }] };
    let plan = restore::plan(&m, &idx, &scope, dest.len(), 512).unwrap();
    assert_eq!(plan.patches.len(), 2);
    let done = restore::execute(&mut a, &plan, &dest, 0, None, &mut |_, _| {}, &mut |_| {}, &AtomicBool::new(false)).unwrap();
    assert_eq!(done.patched.len(), 2);
    let v = restore::verify(&m, &plan, &dest, &scope, &AtomicBool::new(false), &mut |_, _| {}).unwrap();
    assert!(v.data_mismatches.is_empty() && v.filesystems.iter().all(|f| f.2), "{v:?}");
    let ntfs = assert_fs(&dest, 4 * MIB, 30 * MIB, FsKind::Ntfs);
    assert_eq!(ntfs.start_field, 4 * MIB / 512, "hidden sectors updated");
    let ex = assert_fs(&dest, 40 * MIB, 20 * MIB, FsKind::ExFat);
    assert_eq!(ex.start_field, 40 * MIB / 512, "exFAT partition offset updated and resealed");
    // Too small, or sector size too large: refused before anything is written.
    let small = Scope::Partitions { map: vec![Mapping { part: 0, dest_offset: 4 * MIB, dest_length: 10 * MIB }] };
    assert!(restore::plan(&m, &idx, &small, dest.len(), 512).is_err());
    assert!(restore::plan(&m, &idx, &scope, dest.len(), 4096).unwrap_err().contains("4096-byte sectors"));
    assert!(restore::plan(&m, &idx, &Scope::Partitions { map: vec![Mapping { part: 1, dest_offset: 4 * MIB, dest_length: 50 * MIB }] }, dest.len(), 512).is_err(), "excluded partition");
}

#[test]
fn smaller_destination_and_different_sector_sizes() {
    let src: Arc<dyn Device> = Arc::new(source_disk(true, 512));
    let (made, _) = make_archive(src, true, Choice::Auto, None, 0, Compression::RECOMMENDED);
    let (mut a, m, idx) = load(&made.path, None);
    // 82 MiB still holds every partition (they end at 81 MiB) plus the backup table.
    let dest = Memory::new(82 * MIB, 512);
    let scope = Scope::Disk { new_identity: true };
    let plan = restore::plan(&m, &idx, &scope, dest.len(), 512).unwrap();
    restore::execute(&mut a, &plan, &dest, 0, Some(crate::clone::random_guid()), &mut |_, _| {}, &mut |_| {}, &AtomicBool::new(false)).unwrap();
    let v = restore::verify(&m, &plan, &dest, &scope, &AtomicBool::new(false), &mut |_, _| {}).unwrap();
    assert!(v.table_ok && v.filesystems.iter().all(|f| f.2), "{v:?}");
    // One MiB less no longer holds the layout as it is: NTFS is planned smaller instead.
    assert!(restore::plan(&m, &idx, &scope, 81 * MIB, 512).unwrap().fit.is_some());
    assert!(restore::plan(&m, &idx, &scope, 50 * MIB, 512).unwrap_err().contains("smaller"));
    assert!(restore::plan(&m, &idx, &scope, 200 * MIB, 4096).unwrap_err().contains("sector"));

    // A 4K-sector source disk backs up and restores the same way.
    let d4 = source_disk(true, 4096);
    assert_fs(&d4, MIB, 24 * MIB, FsKind::Ntfs);
    let src4: Arc<dyn Device> = Arc::new(d4);
    let (made4, _) = make_archive(src4, true, Choice::Auto, None, 0, Compression::RECOMMENDED);
    let (mut a4, m4, idx4) = load(&made4.path, None);
    assert_eq!(m4.source.logical_sector, 4096);
    let dest4 = Memory::new(100 * MIB, 4096);
    let plan4 = restore::plan(&m4, &idx4, &scope, dest4.len(), 4096).unwrap();
    restore::execute(&mut a4, &plan4, &dest4, 0, Some(crate::clone::random_guid()), &mut |_, _| {}, &mut |_| {}, &AtomicBool::new(false)).unwrap();
    let v4 = restore::verify(&m4, &plan4, &dest4, &scope, &AtomicBool::new(false), &mut |_, _| {}).unwrap();
    assert!(v4.table_ok && v4.filesystems.iter().all(|f| f.2), "{v4:?}");
}

#[test]
fn interrupted_restore_resumes_only_onto_an_unchanged_destination() {
    let src: Arc<dyn Device> = Arc::new(source_disk(true, 512));
    let (made, _) = make_archive(src, true, Choice::EverySector, None, 0, Compression::RECOMMENDED);
    let (mut a, m, idx) = load(&made.path, None);
    let dest = Memory::new(96 * MIB, 512);
    let scope = Scope::Disk { new_identity: false };
    let plan = restore::plan(&m, &idx, &scope, dest.len(), 512).unwrap();
    // "Interrupted" after 100 chunks: write them by hand.
    for w in &plan.writes[..100] {
        dest.write_at(w.dest, &a.read_chunk(&w.entry).unwrap()).unwrap();
    }
    restore::check_written(&plan, &dest, 100, &AtomicBool::new(false)).unwrap();
    restore::execute(&mut a, &plan, &dest, 100, None, &mut |_, _| {}, &mut |_| {}, &AtomicBool::new(false)).unwrap();
    let v = restore::verify(&m, &plan, &dest, &scope, &AtomicBool::new(false), &mut |_, _| {}).unwrap();
    assert!(v.table_ok && v.data_mismatches.is_empty(), "{v:?}");
    // Something changed the destination in between: refused.
    let d2 = Memory::new(96 * MIB, 512);
    for w in &plan.writes[..100] {
        d2.write_at(w.dest, &a.read_chunk(&w.entry).unwrap()).unwrap();
    }
    d2.write_at(plan.writes[50].dest, &[1u8; 512]).unwrap();
    assert!(restore::check_written(&plan, &d2, 100, &AtomicBool::new(false)).unwrap_err().contains("changed"));
}

#[test]
fn interrupted_backup_resumes_after_checking_the_source() {
    let src_mem = Arc::new(source_disk(true, 512));
    let src: Arc<dyn Device> = src_mem.clone();
    let dir = tmpdir("resume");
    let path = dir.join("R.dsb");
    let t = table::read_table(src.as_ref()).unwrap();
    let sel = Selection { whole_disk: true, parts: vec![], excluded: vec![] };
    let b = source::build(src.as_ref(), &t, &sel, Choice::EverySector, true, &[], &|_| "x".into(), &|_| (String::new(), String::new())).unwrap();
    let chunk = 256 * 1024;
    let pieces = capture::pieces(&b.extents, chunk);
    let m = manifest(src.as_ref(), &t, &b, "disk", Compression::RECOMMENDED, chunk as u32, &pieces);
    let perf = Performance { chunk_size: chunk as u32, workers: 2, readers: 1, window: 4, background: false, on_error: "stop".into() };
    // The source "disconnects" after 150 reads.
    struct Failing(Arc<Memory>, Arc<std::sync::atomic::AtomicU64>);
    impl Device for Failing {
        fn read_at(&self, o: u64, b: &mut [u8]) -> std::io::Result<()> {
            if self.1.fetch_add(1, Relaxed) >= 150 {
                return Err(std::io::Error::other("device removed"));
            }
            self.0.read_at(o, b)
        }
        fn write_at(&self, _: u64, _: &[u8]) -> std::io::Result<()> { unreachable!() }
        fn flush(&self) -> std::io::Result<()> { Ok(()) }
        fn len(&self) -> u64 { self.0.len() }
        fn sector(&self) -> u64 { 512 }
    }
    let count = Arc::new(std::sync::atomic::AtomicU64::new(0));
    let (sm, c2) = (src_mem.clone(), count.clone());
    let failing: Opener = Arc::new(move |_| Ok(Box::new(Failing(sm.clone(), c2.clone())) as Box<dyn Device>));
    let job = Job {
        path: &path,
        split: 0,
        secrets: Some(Secrets { password: Some(Zeroizing::new("pw".into())), recovery: None, kdf: Kdf::TEST }),
        manifest: m.clone(),
        pieces: pieces.clone(),
        perf: perf.clone(),
        open: failing,
        stats: Arc::new(Stats::default()),
        cancel: &AtomicBool::new(false),
    };
    assert!(backup(job, &mut |_, _, _| {}).is_err());
    let partial = dir.join("R.dsb.unverified");
    assert!(partial.exists() && !path.exists(), "kept as incomplete, never as a backup");
    let a = Archive::open(&partial).unwrap();
    assert_eq!(a.completeness, Completeness::Incomplete);
    // Continue it (wrong password first).
    let cancel = AtomicBool::new(false);
    assert!(resume(&partial, Some("bad"), &pieces, &m.plan_hash, &perf, opener(src.clone()), Arc::new(Stats::default()), &cancel, &mut |_, _, _| {}, &mut |_, _, _| {}).is_err());
    let (sealed, _) = resume(&partial, Some("pw"), &pieces, &m.plan_hash, &perf, opener(src.clone()), Arc::new(Stats::default()), &cancel, &mut |_, _, _| {}, &mut |_, _, _| {}).unwrap();
    let paths = sealed.publish().unwrap();
    assert_eq!(paths, vec![path.clone()]);
    let (mut a, m2, idx) = load(&path, Some("pw"));
    assert_eq!(idx.len(), pieces.len());
    let dest = Memory::new(96 * MIB, 512);
    let plan = restore::plan(&m2, &idx, &Scope::Disk { new_identity: false }, dest.len(), 512).unwrap();
    restore::execute(&mut a, &plan, &dest, 0, None, &mut |_, _| {}, &mut |_| {}, &cancel).unwrap();
    assert_eq!(dest.snapshot(), src_mem.snapshot());

    // A source that changed in between is refused.
    let dir2 = tmpdir("resume2");
    let path2 = dir2.join("S.dsb");
    count.store(0, Relaxed);
    let (sm, c2) = (src_mem.clone(), count.clone());
    let failing: Opener = Arc::new(move |_| Ok(Box::new(Failing(sm.clone(), c2.clone())) as Box<dyn Device>));
    let job = Job { path: &path2, split: 0, secrets: None, manifest: m.clone(), pieces: pieces.clone(), perf: perf.clone(), open: failing, stats: Arc::new(Stats::default()), cancel: &cancel };
    assert!(backup(job, &mut |_, _, _| {}).is_err());
    src_mem.write_at(2 * MIB, &[0x55; 4096]).unwrap();
    let e = resume(&dir2.join("S.dsb.unverified"), None, &pieces, &m.plan_hash, &perf, opener(src), Arc::new(Stats::default()), &cancel, &mut |_, _, _| {}, &mut |_, _, _| {}).err().unwrap();
    assert!(e.contains("source changed"), "{e}");
    let _ = std::fs::remove_dir_all(dir);
    let _ = std::fs::remove_dir_all(dir2);
}

/// Wrong password, altered bytes anywhere, truncation, missing parts, swapped chunks.
#[test]
fn damage_and_tampering_are_detected() {
    let src: Arc<dyn Device> = Arc::new(source_disk(true, 512));
    let (made, _) = make_archive(src.clone(), true, Choice::Auto, Some("secret"), 0, Compression::RECOMMENDED);
    let bytes = std::fs::read(&made.path).unwrap();
    let check = |b: &[u8]| -> Result<(), String> {
        let p = made.dir.join("t.dsb");
        std::fs::write(&p, b).unwrap();
        let mut a = Archive::open(&p)?;
        if a.completeness != Completeness::Complete {
            return Err("incomplete".into());
        }
        a.unlock_password("secret")?;
        a.structure(&mut |_, _| {}, &|| false, true)?;
        let m: Manifest = serde_json::from_slice(&a.manifest_raw()?).map_err(|e| e.to_string())?;
        let _ = m;
        for e in a.index()? {
            a.read_chunk(&e)?;
        }
        Ok(())
    };
    check(&bytes).unwrap();
    // Flip one bit at many places: header, records, chunk data, index, trailer.
    let n = bytes.len();
    for at in [9, 70, 200, 400, n / 3, n / 2, n - 1000, n - 200, n - 100, n - 5] {
        let mut b = bytes.clone();
        b[at] ^= 0x04;
        assert!(check(&b).is_err(), "a change at byte {at} of {n} went unnoticed");
    }
    // Truncated anywhere: incomplete or damaged, never accepted.
    for cut in [100, n / 2, n - 1, n - 160] {
        assert!(check(&bytes[..cut]).is_err(), "cut at {cut}");
    }
    // Tampering with a record and fixing up its unkeyed checksums is caught by the
    // authentication.
    let mut a = Archive::open(&made.path).unwrap();
    a.unlock_password("secret").unwrap();
    let idx = a.index().unwrap();
    let e = idx[idx.len() / 2];
    let mut b = bytes.clone();
    let payload_at = (e.at + format::RECORD as u64) as usize;
    let len = (e.record_len as usize) - format::RECORD;
    b[payload_at + 30] ^= 1;
    let rh = format::RecordHeader::new(format::Kind::Chunk, true, e.seq, &b[payload_at..payload_at + len]);
    b[e.at as usize..payload_at].copy_from_slice(&rh.encode());
    assert!(check(&b).is_err());
    // A complete unencrypted archive reports a damaged chunk by number.
    let (plain, _) = make_archive(src, true, Choice::Auto, None, 0, Compression::RECOMMENDED);
    let mut pa = Archive::open(&plain.path).unwrap();
    let pidx = pa.index().unwrap();
    let pe = *pidx.iter().find(|e| e.record_len > 400).expect("a compressed chunk");
    let mut pb = std::fs::read(&plain.path).unwrap();
    pb[(pe.at + 100) as usize] ^= 1;
    let p2 = plain.dir.join("x.dsb");
    std::fs::write(&p2, &pb).unwrap();
    let mut a2 = Archive::open(&p2).unwrap();
    assert!(a2.read_chunk(&pe).is_err());
    assert!(a2.structure(&mut |_, _| {}, &|| false, true).unwrap_err().contains("damaged"));
}

#[test]
fn missing_and_misplaced_parts() {
    let disk = source_disk(false, 512);
    add_noise(&disk);
    let src: Arc<dyn Device> = Arc::new(disk);
    let (made, _) = make_archive(src, true, Choice::EverySector, None, 16 * MIB, Compression { algorithm: codec::Algorithm::None, level: 0, skip_random: false });
    let p2 = made.dir.join("Dewako_Backup_test.dsb.002");
    assert!(p2.exists());
    let moved = made.dir.join("elsewhere");
    std::fs::rename(&p2, &moved).unwrap();
    let a = Archive::open(&made.path).unwrap();
    assert_ne!(a.completeness, Completeness::Complete);
    std::fs::rename(&moved, &p2).unwrap();
    assert_eq!(Archive::open(&made.path).unwrap().completeness, Completeness::Complete);
    // A part from another archive in its place is named.
    let mut b = std::fs::read(&p2).unwrap();
    b[10] ^= 1; // archive id inside the part header (its CRC then fails too)
    std::fs::write(&p2, &b).unwrap();
    let a = Archive::open(&made.path).unwrap();
    assert_eq!(a.completeness, Completeness::MissingParts);
}

#[test]
fn malformed_archives_never_crash() {
    let dir = tmpdir("fuzz");
    let src: Arc<dyn Device> = Arc::new(source_disk(true, 512));
    let (made, _) = make_archive(src, true, Choice::Auto, None, 0, Compression::RECOMMENDED);
    let bytes = std::fs::read(&made.path).unwrap();
    let mut seed = 0x9E37_79B9_7F4A_7C15u64;
    for round in 0..300 {
        let mut b = bytes.clone();
        for _ in 0..1 + round % 8 {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            let at = (seed % b.len() as u64) as usize;
            b[at] = (seed >> 32) as u8;
        }
        if round % 5 == 0 {
            b.truncate((seed % b.len() as u64) as usize);
        }
        let p = dir.join(format!("f{round}.dsb"));
        std::fs::write(&p, &b).unwrap();
        if let Ok(mut a) = Archive::open(&p) {
            let _ = a.structure(&mut |_, _| {}, &|| false, true);
            if let Ok(idx) = a.index() {
                for e in idx.iter().take(5) {
                    let _ = a.read_chunk(e);
                }
            }
            let _ = a.manifest_raw();
        }
        let _ = std::fs::remove_file(&p);
    }
    assert!(Archive::open(&dir.join("missing.dsb")).is_err());
    std::fs::write(dir.join("short.dsb"), b"\x89DSB").unwrap();
    assert!(Archive::open(&dir.join("short.dsb")).is_err());
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn large_index_and_random_access() {
    let dir = tmpdir("big");
    let path = dir.join("big.dsb");
    let mut w = archive::Writer::create(archive::NewArchive { path: &path, split: 0, chunk_size: 4096, public: serde_json::json!({}), secrets: None }).unwrap();
    let manifest_at = w.record(format::Kind::Manifest, 0, b"{}").unwrap();
    let n = 200_000u64;
    let c = Compression::RECOMMENDED;
    let id = w.archive_id();
    for i in 0..n {
        let data = (i as u32).to_le_bytes().repeat(1024);
        let (p, sl, payload) = archive::seal_chunk(None, &id, i + 1, i * 4096, 0, 0, &data, &c);
        w.chunk(i + 1, p, sl, &payload).unwrap();
    }
    let t = std::time::Instant::now();
    w.finish(manifest_at, n + 1, &serde_json::json!({})).unwrap();
    let finish_ms = t.elapsed().as_millis();
    let t = std::time::Instant::now();
    let mut a = Archive::open(&path).unwrap();
    let idx = a.index().unwrap();
    let open_ms = t.elapsed().as_millis();
    assert_eq!(idx.len() as u64, n);
    for i in [0, 1, 99_999, 199_999] {
        let d = a.read_chunk(&idx[i]).unwrap();
        assert_eq!(&d[..4], &(i as u32).to_le_bytes());
    }
    println!("200,000 chunks: finish (with full structure check) {finish_ms} ms, open + index {open_ms} ms");
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn file_archives_back_up_and_extract_safely() {
    let dir = tmpdir("files");
    let root = dir.join("Docs");
    std::fs::create_dir_all(root.join("sub")).unwrap();
    std::fs::write(root.join("a.txt"), b"hello").unwrap();
    std::fs::write(root.join("sub").join("big.bin"), vec![7u8; 3 << 20]).unwrap();
    std::fs::write(root.join("empty.txt"), b"").unwrap();
    let c = files::collect(&[root.clone()], &|p| p.to_path_buf()).unwrap();
    let ext = files::extents(&c);
    let chunk = 1 << 20;
    let pieces = capture::pieces(&ext, chunk);
    let srcs = c.sources.clone();
    let open: Opener = Arc::new(move |i| {
        let (_, p) = srcs.iter().find(|(n, _)| *n as usize + 1 == i).ok_or("no such file")?;
        Ok(Box::new(files::FileDev::open(p)?) as Box<dyn Device>)
    });
    let path = dir.join("files.dsb");
    let m = Manifest {
        format: "DSB 1.0".into(), tool: TOOL.into(), created: 0, kind: "files".into(), description: String::new(), tags: vec![],
        source: SourceDisk::default(), partitions: vec![], disk_ranges: vec![], method: "files".into(), compression: Compression::RECOMMENDED,
        encryption: "none".into(), chunk_size: chunk as u32, mode: "test".into(), files: c.entries.clone(), file_roots: vec![root.display().to_string()],
        limitations: vec![], plan_hash: capture::plan_hash(&pieces),
    };
    let job = Job {
        path: &path, split: 0, secrets: None, manifest: m, pieces,
        perf: Performance { chunk_size: chunk as u32, workers: 2, readers: 2, window: 4, background: false, on_error: "stop".into() },
        open, stats: Arc::new(Stats::default()), cancel: &AtomicBool::new(false),
    };
    backup(job, &mut |_, _, _| {}).unwrap().0.publish().unwrap();
    let (mut a, m, idx) = load(&path, None);
    let out = dir.join("out");
    let r = files::extract(&mut a, &m.files, &idx, &[], &out, false, &AtomicBool::new(false), &mut |_, _| {}).unwrap();
    assert_eq!((r.files, r.folders), (3, 2));
    assert_eq!(std::fs::read(out.join("Docs").join("a.txt")).unwrap(), b"hello");
    assert_eq!(std::fs::read(out.join("Docs").join("sub").join("big.bin")).unwrap(), vec![7u8; 3 << 20]);
    // Only one file, and never over an existing one unless asked.
    let r2 = files::extract(&mut a, &m.files, &idx, &["Docs/a.txt".into()], &out, false, &AtomicBool::new(false), &mut |_, _| {}).unwrap();
    assert_eq!(r2.files, 0);
    assert_eq!(r2.skipped.len(), 1);
    // A hostile name in a manifest is refused, and nothing is written outside.
    let mut evil = m.files.clone();
    evil[1].path = "../../escaped.txt".into();
    let r3 = files::extract(&mut a, &evil, &idx, &[], &dir.join("out2"), false, &AtomicBool::new(false), &mut |_, _| {}).unwrap();
    assert!(r3.skipped.iter().any(|s| s.contains("unsafe name")));
    assert!(!dir.join("escaped.txt").exists() && !dir.parent().unwrap().join("escaped.txt").exists());
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn layout_only_restore_rebuilds_the_table() {
    let src: Arc<dyn Device> = Arc::new(source_disk(true, 512));
    let (made, _) = make_archive(src, true, Choice::Auto, None, 0, Compression::RECOMMENDED);
    let (mut a, m, idx) = load(&made.path, None);
    let dest = Memory::new(100 * MIB, 512);
    let scope = Scope::LayoutOnly { new_identity: true };
    let plan = restore::plan(&m, &idx, &scope, dest.len(), 512).unwrap();
    assert!(plan.warnings.iter().any(|w| w.contains("Only the partition table")));
    // The table areas and the gaps outside partitions; nothing inside a partition.
    assert!(plan.bytes <= 16 * MIB, "{}", plan.bytes);
    assert!(plan.writes.iter().all(|w| w.entry.prelude.part == format::NO_PART));
    restore::execute(&mut a, &plan, &dest, 0, Some(crate::clone::random_guid()), &mut |_, _| {}, &mut |_| {}, &AtomicBool::new(false)).unwrap();
    let t = table::read_table(&dest).unwrap();
    assert_eq!(t.entries.len(), 3);
    assert!(t.backup_ok);
}

/// A sealed record opens only at its own place: same archive, kind and sequence number.
/// So records cannot be swapped, reordered, re-labelled or moved between archives.
#[test]
fn sealed_records_are_bound_to_their_place() {
    let key = crypto::new_key();
    let (a, b) = ([1u8; 16], [2u8; 16]);
    let sealed = crypto::seal(&key, &format::aad(&a, format::Kind::Chunk, 7), b"chunk data");
    assert_eq!(crypto::open(&key, &format::aad(&a, format::Kind::Chunk, 7), &sealed).unwrap(), b"chunk data");
    assert!(crypto::open(&key, &format::aad(&a, format::Kind::Chunk, 8), &sealed).is_err(), "moved to another place");
    assert!(crypto::open(&key, &format::aad(&a, format::Kind::Index, 7), &sealed).is_err(), "relabelled");
    assert!(crypto::open(&key, &format::aad(&b, format::Kind::Chunk, 7), &sealed).is_err(), "moved to another archive");
    assert!(crypto::open(&crypto::new_key(), &format::aad(&a, format::Kind::Chunk, 7), &sealed).is_err(), "another key");
}

#[test]
fn a_whole_disk_fits_a_smaller_disk_by_shrinking_ntfs_and_moving_the_rest() {
    let src: Arc<dyn Device> = Arc::new(source_disk(true, 512));
    let (made, _) = make_archive(src.clone(), true, Choice::Auto, None, 0, Compression::RECOMMENDED);
    let (mut a, m, idx) = load(&made.path, None);
    let scope = Scope::Disk { new_identity: false };

    // Far too small: the other partitions alone do not fit.
    let tiny = restore::plan(&m, &idx, &scope, 50 * MIB, 512).unwrap_err();
    assert!(tiny.contains("smaller"), "{tiny}");

    let dest = Memory::new(80 * MIB, 512);
    dest.write_at(0, &vec![0xAA; 80 * MIB as usize]).unwrap();
    let plan = restore::plan(&m, &idx, &scope, dest.len(), 512).unwrap();
    let f = plan.fit.clone().expect("a fit plan");
    assert_eq!((f.offset, f.old_length), (MIB, 24 * MIB));
    // FAT32 and exFAT keep their sizes and end at the last whole MiB before the backup table.
    assert_eq!(f.places, vec![(f.part, MIB, MIB, 22 * MIB), (1, 25 * MIB, 23 * MIB, 40 * MIB), (2, 65 * MIB, 63 * MIB, 16 * MIB)]);
    assert!(plan.writes.iter().all(|w| w.entry.prelude.part != f.part));
    assert!(plan.warnings.iter().any(|w| w.contains("made smaller")), "{:?}", plan.warnings);

    let done = restore::execute(&mut a, &plan, &dest, 0, None, &mut |_, _| {}, &mut |_| {}, &AtomicBool::new(false)).unwrap();
    assert_eq!(done.table, "Gpt");
    // The table lists every partition at its new place, with the original IDs.
    let t = table::read_table(&dest).unwrap();
    assert!(t.backup_ok && !t.has_errors(), "{:?}", t.issues);
    let t0 = table::read_table(&*src).unwrap();
    assert_eq!(t.disk_id, t0.disk_id);
    for (_, from, to, len) in &f.places {
        let e = t.entries.iter().find(|e| e.offset == *to).expect("moved entry");
        assert_eq!(e.length, *len);
        let e0 = t0.entries.iter().find(|e| e.offset == *from).unwrap();
        assert_eq!(e.unique, e0.unique);
    }
    // The moved file systems are whole and know their new starts; the NTFS partition is
    // copied in by the caller (from the shrunk virtual disk), so it is not checked here.
    let v = restore::verify(&m, &plan, &dest, &scope, &AtomicBool::new(false), &mut |_, _| {}).unwrap();
    assert!(v.data_mismatches.is_empty() && v.table_ok, "{v:?}");
    for fs in v.filesystems.iter().filter(|x| x.1 != "NTFS") {
        assert!(fs.2, "{fs:?}");
    }
    let fat = sfs::analyze(&Part { dev: &dest, offset: 23 * MIB, length: 40 * MIB }, false, false);
    assert_eq!(fat.start_field, 23 * MIB / 512);
}

/// Part of a partition that is in the archive as zeros on purpose (Windows' own snapshot
/// storage of a live backup) is announced by every kind of restore plan, for that partition
/// only, and by no plan for an archive that holds everything exactly.
#[test]
fn every_restore_plan_names_the_partitions_that_hold_zeroed_ranges() {
    let src: Arc<dyn Device> = Arc::new(source_disk(true, 512));
    let (made, _) = make_archive(src, true, Choice::Auto, None, 0, Compression::RECOMMENDED);
    let (_a, mut m, idx) = load(&made.path, None);
    let (ntfs, other) = (m.partitions[0].number, m.partitions[2].number);
    let warned = |plan: &restore::RestorePlan, number: u32| plan.warnings.iter().filter(|w| w.starts_with(&format!("Partition {number} (")) && w.contains("snapshot storage") && w.contains("restored as zeros")).count();

    // An exact archive: nothing to say.
    let dest = Memory::new(100 * MIB, 512);
    let exact = restore::plan(&m, &idx, &Scope::Disk { new_identity: true }, dest.len(), 512).unwrap();
    assert_eq!((warned(&exact, ntfs), warned(&exact, other)), (0, 0), "{:?}", exact.warnings);

    m.partitions[0].exclusions = vec![super::manifest::Exclusion { what: "System Volume Information\\{x}".into(), offset: 4096, length: 32 * MIB, why: "test".into() }];

    // A whole disk onto the same layout, and onto a smaller disk that shrinks NTFS (a different code path).
    let whole = restore::plan(&m, &idx, &Scope::Disk { new_identity: true }, dest.len(), 512).unwrap();
    assert_eq!((warned(&whole, ntfs), warned(&whole, other)), (1, 0), "{:?}", whole.warnings);
    let small = restore::plan(&m, &idx, &Scope::Disk { new_identity: false }, 80 * MIB, 512).unwrap();
    assert!(small.fit.is_some());
    assert_eq!((warned(&small, ntfs), warned(&small, other)), (1, 0), "{:?}", small.warnings);

    // Chosen partitions: only a restored partition is announced, not one left out of the mapping.
    let with = |part: u16, at: u64, len: u64| Scope::Partitions { map: vec![Mapping { part, dest_offset: at, dest_length: len }] };
    let dest2 = Memory::new(80 * MIB, 512);
    let ntfs_only = restore::plan(&m, &idx, &with(0, 4 * MIB, 30 * MIB), dest2.len(), 512).unwrap();
    assert_eq!((warned(&ntfs_only, ntfs), warned(&ntfs_only, other)), (1, 0), "{:?}", ntfs_only.warnings);
    let exfat_only = restore::plan(&m, &idx, &with(2, 40 * MIB, 20 * MIB), dest2.len(), 512).unwrap();
    assert_eq!((warned(&exfat_only, ntfs), warned(&exfat_only, other)), (0, 0), "{:?}", exfat_only.warnings);

    // Only the table: no partition data is written, so nothing is zeroed by it.
    let layout = restore::plan(&m, &idx, &Scope::LayoutOnly { new_identity: true }, dest.len(), 512).unwrap();
    assert_eq!(warned(&layout, ntfs), 0, "{:?}", layout.warnings);

    // The same text lists it for a person reading the archive (dsb info).
    assert_eq!(m.partitions[0].exclusion_lines().len(), 1);
    assert!(m.partitions[2].exclusion_lines().is_empty());
}

/// A source "file" in memory, of which one stretch cannot be read.
struct BadSpot(Arc<Memory>, Option<(u64, u64)>);
impl Device for BadSpot {
    fn read_at(&self, o: u64, b: &mut [u8]) -> std::io::Result<()> {
        if self.1.is_some_and(|(from, len)| o < from + len && from < o + b.len() as u64) {
            return Err(std::io::Error::other("unreadable"));
        }
        self.0.read_at(o, b)
    }
    fn write_at(&self, _: u64, _: &[u8]) -> std::io::Result<()> {
        Err(std::io::Error::other("read only"))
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

const FILE_PIECE: u64 = 64 * 1024;

/// Source `n + 1` is file `n`; `bad[n]` is a stretch of it that cannot be read.
fn open_files(files: &[Arc<Memory>], bad: [Option<(u64, u64)>; 3]) -> Opener {
    let files = files.to_vec();
    Arc::new(move |i| Ok(Box::new(BadSpot(files[i - 1].clone(), bad[i - 1])) as Box<dyn Device>))
}

/// A real file backup of three files of two pieces each, with the given bad stretches.
struct FileBackup {
    made: Made,
    files: Vec<Arc<Memory>>,
    pieces: Vec<capture::Extent>,
    idx: Vec<format::IndexEntry>,
    results: super::manifest::Results,
}

impl FileBackup {
    fn with(bad: [Option<(u64, u64)>; 3]) -> FileBackup {
        let files: Vec<Arc<Memory>> = (0..3u8)
            .map(|n| {
                let m = Arc::new(Memory::new(2 * FILE_PIECE, 512));
                m.data.lock().unwrap().fill(n + 1);
                m
            })
            .collect();
        let extents: Vec<capture::Extent> = (0..3)
            .map(|n| capture::Extent { offset: n, length: 2 * FILE_PIECE, part: super::files::FILE_PART, source: n as usize + 1, source_offset: 0 })
            .collect();
        let pieces = capture::pieces(&extents, FILE_PIECE);
        let m = Manifest {
            format: "DSB 1.0".into(),
            tool: TOOL.into(),
            created: 0,
            kind: "files".into(),
            description: "test".into(),
            tags: vec![],
            source: SourceDisk::default(),
            partitions: vec![],
            disk_ranges: vec![],
            method: "files".into(),
            compression: Compression::RECOMMENDED,
            encryption: "none".into(),
            chunk_size: FILE_PIECE as u32,
            mode: "test".into(),
            files: vec![],
            file_roots: vec![],
            limitations: vec![],
            plan_hash: capture::plan_hash(&pieces),
        };
        let dir = tmpdir("files-readback");
        let path = dir.join("F.dsb");
        let made = Made { path: path.clone(), dir };
        let job = Job {
            path: &path,
            split: 0,
            secrets: None,
            manifest: m,
            pieces: pieces.clone(),
            perf: Performance { chunk_size: FILE_PIECE as u32, workers: 2, readers: 2, window: 4, background: false, on_error: "skip".into() },
            open: open_files(&files, bad),
            stats: Arc::new(Stats::default()),
            cancel: &AtomicBool::new(false),
        };
        let (sealed, results) = backup(job, &mut |_, _, _| {}).unwrap();
        sealed.publish().unwrap();
        let (_, _, idx) = load(&made.path, None);
        FileBackup { made, files, pieces, idx, results }
    }

    /// Read-back with one byte of one file changed for its duration.
    fn read_back_with_change(&self, bad_now: [Option<(u64, u64)>; 3], change: Option<(usize, u64)>) -> Result<super::engine::ReadBack, String> {
        let flip = || {
            if let Some((file, at)) = change {
                self.files[file].data.lock().unwrap()[at as usize] ^= 0x40;
            }
        };
        flip();
        let total = self.pieces.iter().map(|p| p.length).sum();
        let r = super::engine::read_back(&self.idx, &self.pieces, &open_files(&self.files, bad_now), &self.results.unreadable, &self.results.unreadable_files, total);
        flip();
        r
    }
}

const NONE_BAD: [Option<(u64, u64)>; 3] = [None, None, None];

/// Only file `file` has a bad stretch.
fn one_bad(file: usize, from: u64, len: u64) -> [Option<(u64, u64)>; 3] {
    let mut bad = NONE_BAD;
    bad[file] = Some((from, len));
    bad
}

/// An unreadable sector excuses nothing in any other file. Every pair of files is tried, with the
/// bad sector and the change in either order, at the start of the file (where the old matching by
/// file number reached furthest) and in either piece of the changed file.
#[test]
fn a_bad_sector_in_one_file_never_excuses_a_difference_in_another() {
    for bad in 0..3 {
        let b = FileBackup::with(one_bad(bad, 100, 100));
        assert_eq!(b.results.unreadable_files, vec![super::manifest::FileRange { file: bad as u64, offset: 0, length: 512 }]);
        for changed in (0..3).filter(|c| *c != bad) {
            for at in [1000, FILE_PIECE + 1000] {
                let e = b.read_back_with_change(NONE_BAD, Some((changed, at))).unwrap_err();
                assert!(e.contains(&format!("file number {changed} ")) && e.contains(&format!("at byte {} of that file", at / FILE_PIECE * FILE_PIECE)), "bad {bad}, changed {changed} at {at}: {e}");
            }
        }
        assert!(b.made.path.exists());
    }
}

/// The bad sector's own file is treated as a disk is: the listed sector alone is not compared,
/// and the piece that holds it is counted; every other byte, of that piece too, is compared.
#[test]
fn a_bad_sector_excuses_only_itself_in_its_own_file() {
    // In the second piece of file 1.
    let b = FileBackup::with(one_bad(1, FILE_PIECE + 100, 100));
    assert_eq!(b.results.unreadable_files, vec![super::manifest::FileRange { file: 1, offset: FILE_PIECE, length: 512 }]);
    // The list by number alone does not say where: it is kept only for its count.
    assert_eq!(b.results.unreadable.len(), 1);

    // The sector reads at read-back: it is not looked at, and the rest of its piece matches.
    let rb = b.read_back_with_change(NONE_BAD, None).unwrap();
    assert_eq!((rb.pieces, rb.matched_pieces, rb.partial_pieces, rb.partial_bytes, rb.listed_bytes), (6, 5, 1, FILE_PIECE, 512), "{rb:?}");
    let t = rb.text();
    assert!(t.starts_with("NOT every byte was compared") && t.contains("512 byte(s)"), "{t}");
    assert!(!t.contains("every chunk's content matched"), "{t}");
    assert_eq!(super::engine::achieved_level("readback", true, Some(&rb)), "chunks (read-back incomplete)");

    // The sector still fails: the same result.
    assert_eq!(b.read_back_with_change(one_bad(1, FILE_PIECE + 100, 100), None).unwrap(), rb);
    // A change inside the listed sector is not seen; one outside it, in the same piece, fails.
    assert_eq!(b.read_back_with_change(NONE_BAD, Some((1, FILE_PIECE + 100))).unwrap(), rb);
    let e = b.read_back_with_change(NONE_BAD, Some((1, FILE_PIECE + 1000))).unwrap_err();
    assert!(e.contains("file number 1 ") && e.contains(&format!("at byte {FILE_PIECE} of that file")), "{e}");

    // The other piece of the same file has no bad sector: a difference there fails.
    let e = b.read_back_with_change(NONE_BAD, Some((1, 1000))).unwrap_err();
    assert!(e.contains("file number 1 ") && e.contains("at byte 0 of that file"), "{e}");

    // A piece of another file that becomes unreadable fails: the backup could read it.
    let e = b.read_back_with_change(one_bad(2, FILE_PIECE + 100, 100), None).unwrap_err();
    assert!(e.contains("could not read file number 2 ") && e.contains(&format!("at byte {FILE_PIECE} of that file")), "{e}");
}

/// Healthy files: nothing is listed, the read-back is complete and says so, and a difference fails.
#[test]
fn healthy_files_read_back_completely_and_any_difference_fails() {
    let b = FileBackup::with(NONE_BAD);
    assert!(b.results.unreadable.is_empty() && b.results.unreadable_files.is_empty());
    let rb = b.read_back_with_change(NONE_BAD, None).unwrap();
    assert_eq!((rb.pieces, rb.matched_pieces, rb.matched_bytes), (6, 6, 6 * FILE_PIECE));
    assert!(rb.complete());
    assert!(rb.text().starts_with("every chunk's content matched the source"), "{}", rb.text());
    assert_eq!(super::engine::achieved_level("readback", true, Some(&rb)), "readback");
    for file in 0..3 {
        let e = b.read_back_with_change(NONE_BAD, Some((file, 2 * FILE_PIECE - 1))).unwrap_err();
        assert!(e.contains(&format!("file number {file} ")), "{e}");
    }
    // A record without the list, as every archive made before it is, still reads; an empty list
    // is not written.
    let json = serde_json::to_value(&b.results).unwrap();
    assert!(json.get("unreadable_files").is_none(), "{json}");
    assert!(serde_json::from_value::<super::manifest::Results>(json).unwrap().unreadable_files.is_empty());
}
