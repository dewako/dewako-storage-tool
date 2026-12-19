//! Write protection in the recovery environment, failing closed: a volume is only opened
//! when its disk is confirmed write-protected, or the person allowed writing to it.
//! Opening a volume mounts it, and NTFS writes when it is mounted.

use std::collections::HashSet;
use std::io;
use std::path::{Path, PathBuf};

/// What Windows says about a disk right now.
pub struct State {
    pub offline: bool,
    /// Confirmed write-protected. A query that fails is not a confirmation.
    pub readonly: bool,
    /// The identity of the device that is there now; None if it cannot be told.
    pub id: Option<String>,
}

/// The few things done to a disk here; a stand-in replaces them in tests.
pub trait DiskControl {
    /// None for a number with no disk or no media.
    fn state(&mut self) -> Option<State>;
    fn set_offline(&mut self, on: bool) -> io::Result<()>;
    fn set_readonly(&mut self, on: bool) -> io::Result<()>;
}

#[derive(Debug, PartialEq)]
pub enum Protection {
    /// Online and confirmed write-protected.
    Protected,
    /// The person allowed writing to it.
    Allowed,
    /// Could not be confirmed, so it was left offline: nothing on it can be mounted.
    Offline,
    /// Could neither be protected nor taken offline: its volumes must not be opened.
    Unprotected,
}

/// Brings one disk to a safe state. None when there is no disk.
pub fn protect(disk: &mut dyn DiskControl, allowed: &HashSet<String>) -> Option<Protection> {
    let now = disk.state()?;
    if now.id.as_ref().is_some_and(|id| allowed.contains(id)) {
        return Some(Protection::Allowed);
    }
    if now.readonly && !now.offline {
        return Some(Protection::Protected);
    }
    // Off before anything else, so the volumes are unmounted while the protection is set.
    let offline = now.offline || disk.set_offline(true).is_ok();
    let set = disk.set_readonly(true).is_ok() && disk.state().is_some_and(|s| s.readonly);
    if set && disk.set_offline(false).is_ok() {
        if disk.state().is_some_and(|s| s.readonly) {
            return Some(Protection::Protected);
        }
        return Some(if disk.set_offline(true).is_ok() { Protection::Offline } else { Protection::Unprotected });
    }
    Some(if offline { Protection::Offline } else { Protection::Unprotected })
}

/// What an allowance is recorded as: the device object Windows made when this disk
/// arrived (`\Device\Harddisk5\DR351`, a new one for every arrival), its count of media
/// changes, serial and size. Not the disk number, which a replacement can take over, and
/// nothing from the partition table, which a restore or clone rewrites while writing.
/// None, so never allowed, when the device or the count cannot be read.
pub fn identity(device: Option<&str>, media_changes: Option<u32>, serial: &str, size: u64) -> Option<String> {
    use sha2::{Digest, Sha256};
    let text = format!("{}|{}|{}|{size}", device?, media_changes?, serial.trim());
    Some(Sha256::digest(text.as_bytes()).iter().map(|b| format!("{b:02x}")).collect())
}

/// Kept on the RAM disk: shared by the suite's programs and gone at restart. One empty
/// file for each allowance, named by it, so programs writing at once cannot lose one.
fn store() -> PathBuf {
    let drive = std::env::var("SystemDrive").unwrap_or_else(|_| "X:".into());
    PathBuf::from(format!(r"{drive}\dewako-allowed-writing"))
}

/// The disks the person allowed writing to since the restart. Unreadable means none.
pub fn allowed() -> HashSet<String> {
    allowed_in(&store())
}

pub fn allow(id: &str) -> io::Result<()> {
    allow_in(&store(), id)
}

fn allowed_in(dir: &Path) -> HashSet<String> {
    std::fs::read_dir(dir).into_iter().flatten().flatten().filter_map(|e| e.file_name().into_string().ok()).collect()
}

fn allow_in(dir: &Path, id: &str) -> io::Result<()> {
    std::fs::create_dir_all(dir)?;
    match std::fs::File::create_new(dir.join(id)) {
        Err(e) if e.kind() != io::ErrorKind::AlreadyExists => Err(e),
        _ => Ok(()),
    }
}

/// Whether Windows has confirmed a disk is write-protected: it reports the read-only
/// attribute, or refuses the writability query with "write protected" (19). Any other
/// failure confirms nothing.
pub fn confirmed_readonly(attributes: Option<u64>, writable: Result<(), Option<i32>>) -> bool {
    attributes.is_some_and(|a| a & READ_ONLY != 0) || writable == Err(Some(19))
}

pub const OFFLINE: u64 = 1;
pub const READ_ONLY: u64 = 2;

/// The input of IOCTL_DISK_SET_DISK_ATTRIBUTES that changes one attribute until restart.
///
/// Version is the size of this structure, 40. Microsoft's reference page for it says
/// "sizeof(GET_DISK_ATTRIBUTES)" (16), but Windows 11 (26300) rejects 16 with "The
/// parameter is incorrect" and accepts 40; `real_disk_attributes` checks both.
pub fn attribute_request(attribute: u64, on: bool) -> [u8; 40] {
    let mut input = [0u8; 40];
    input[..4].copy_from_slice(&40u32.to_le_bytes());
    // input[4] is Persist: false.
    input[8..16].copy_from_slice(&if on { attribute } else { 0 }.to_le_bytes());
    input[16..24].copy_from_slice(&attribute.to_le_bytes());
    input
}

/// What a mounted volume says about writing.
#[derive(Debug, PartialEq)]
pub enum VolumeState {
    ReadOnly,
    Writable,
    /// Windows mounts no file system here (none it knows, or BitLocker-locked), so none
    /// can be holding an old read-only state.
    NoFileSystem,
    /// The question failed: nothing is known.
    Unknown(i32),
}

/// `query` is the volume's flags, or the error of asking for them.
pub fn volume_state(query: Result<u32, i32>) -> VolumeState {
    match query {
        Ok(flags) if flags & 0x0008_0000 != 0 => VolumeState::ReadOnly, // FILE_READ_ONLY_VOLUME
        Ok(_) => VolumeState::Writable,
        // ERROR_UNRECOGNIZED_VOLUME, ERROR_UNRECOGNIZED_MEDIA, FVE_E_LOCKED_VOLUME.
        Err(1005 | 1785 | -2_144_272_384) => VolumeState::NoFileSystem,
        Err(code) => VolumeState::Unknown(code),
    }
}

/// Whether the recovery environment treats a disk as read-only until the person allows
/// writing to it. Unlike `unprotected` this includes a disk left offline: offline stops
/// volumes mounting, but raw writes and "bring it online" would still go through.
pub fn needs_allowance(winpe: bool, slow: bool, protected: bool, allowed: bool) -> bool {
    winpe && !allowed && (slow || !protected)
}

/// The disks whose volumes must not be opened: those not known to be safe, and any disk
/// that volumes say they live on but that answered nothing at all.
pub fn closed_set(disks: &[(u32, bool)], volume_disks: impl IntoIterator<Item = u32>) -> HashSet<u32> {
    let mut closed: HashSet<u32> = disks.iter().filter(|d| d.1).map(|d| d.0).collect();
    closed.extend(volume_disks.into_iter().filter(|n| !disks.iter().any(|d| d.0 == *n)));
    closed
}

/// Whether a volume may be opened. `disks` are those it lives on (none if Windows does
/// not say), `closed` the disks that are not safe, `optical` whether it is a CD or DVD.
pub fn may_open(disks: &[u32], closed: &HashSet<u32>, optical: bool) -> bool {
    if disks.is_empty() {
        return optical;
    }
    disks.iter().all(|d| !closed.contains(d))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A pretend disk; the `fail_*` flags model a device that refuses a request.
    #[derive(Default)]
    struct Fake {
        offline: bool,
        readonly: bool,
        fail_offline: bool,
        fail_online: bool,
        fail_readonly: bool,
        ignores_readonly: bool,
        missing: bool,
        id: Option<String>,
    }

    impl DiskControl for Fake {
        fn state(&mut self) -> Option<State> {
            (!self.missing).then(|| State { offline: self.offline, readonly: self.readonly, id: self.id.clone() })
        }
        fn set_offline(&mut self, on: bool) -> io::Result<()> {
            if (on && self.fail_offline) || (!on && self.fail_online) {
                return Err(io::Error::other("refused"));
            }
            self.offline = on;
            Ok(())
        }
        fn set_readonly(&mut self, on: bool) -> io::Result<()> {
            if self.fail_readonly {
                return Err(io::Error::other("not supported"));
            }
            if !self.ignores_readonly {
                self.readonly = on;
            }
            Ok(())
        }
    }

    fn run(mut disk: Fake) -> (Option<Protection>, bool, bool) {
        let p = protect(&mut disk, &HashSet::new());
        (p, disk.offline, disk.readonly)
    }

    #[test]
    fn an_offline_or_writable_disk_ends_online_and_write_protected() {
        for offline in [true, false] {
            assert_eq!(run(Fake { offline, ..Fake::default() }), (Some(Protection::Protected), false, true));
        }
    }

    #[test]
    fn a_disk_that_cannot_be_protected_is_left_offline() {
        for offline in [true, false] {
            assert_eq!(run(Fake { offline, fail_readonly: true, ..Fake::default() }), (Some(Protection::Offline), true, false));
        }
        // Accepting the request is not enough: the disk must then say it is read-only.
        assert_eq!(run(Fake { ignores_readonly: true, ..Fake::default() }), (Some(Protection::Offline), true, false));
        assert_eq!(run(Fake { offline: true, fail_online: true, ..Fake::default() }).0, Some(Protection::Offline));
    }

    #[test]
    fn a_disk_that_refuses_both_is_reported_unprotected() {
        let disk = Fake { fail_offline: true, fail_readonly: true, ..Fake::default() };
        assert_eq!(run(disk).0, Some(Protection::Unprotected));
    }

    #[test]
    fn an_allowed_disk_is_left_as_it_is_and_no_disk_is_skipped() {
        let mut disk = Fake { id: Some("disk-a".into()), ..Fake::default() };
        assert_eq!(protect(&mut disk, &HashSet::from(["disk-a".to_string()])), Some(Protection::Allowed));
        assert!(!disk.readonly);
        assert_eq!(run(Fake { missing: true, ..Fake::default() }).0, None);
    }

    fn arrival(device: &str, changes: u32) -> Option<String> {
        identity(Some(device), Some(changes), "", 2_306_867_200)
    }

    /// Allows the disk that is there, puts `now` in its place and protects again.
    fn after_swapping(first: Option<String>, now: Option<String>, offline: bool) -> (Option<Protection>, bool) {
        let allowed: HashSet<String> = first.into_iter().collect();
        let mut disk = Fake { id: now, offline, ..Fake::default() };
        (protect(&mut disk, &allowed), disk.readonly)
    }

    #[test]
    fn a_replacement_disk_does_not_inherit_the_allowance() {
        // Same number, blank serial, same size: only the arrival differs.
        let first = arrival(r"\Device\Harddisk5\DR350", 0);
        for offline in [true, false] {
            let next = arrival(r"\Device\Harddisk5\DR351", 0);
            assert_eq!(after_swapping(first.clone(), next, offline), (Some(Protection::Protected), true));
        }
    }

    #[test]
    fn a_card_swapped_in_the_same_reader_does_not_inherit_the_allowance() {
        let reader = r"\Device\Harddisk2\DR2";
        assert_eq!(after_swapping(arrival(reader, 0), arrival(reader, 1), false), (Some(Protection::Protected), true));
        assert_eq!(after_swapping(arrival(reader, 1), arrival(reader, 1), false).0, Some(Protection::Allowed));
    }

    #[test]
    fn a_disk_that_cannot_be_identified_is_never_allowed() {
        assert_eq!(identity(None, Some(0), "S", 1), None);
        assert_eq!(identity(Some("d"), None, "S", 1), None);
        assert_eq!(after_swapping(arrival("d", 0), None, false), (Some(Protection::Protected), true));
    }

    #[test]
    fn an_identity_covers_device_media_serial_and_size_and_is_a_file_name() {
        let base = identity(Some("d1"), Some(0), "AAA", 512).unwrap();
        assert_eq!(identity(Some("d1"), Some(0), " AAA ", 512).unwrap(), base);
        for other in [("d2", 0, "AAA", 512), ("d1", 1, "AAA", 512), ("d1", 0, "BBB", 512), ("d1", 0, "AAA", 1024)] {
            assert_ne!(identity(Some(other.0), Some(other.1), other.2, other.3).unwrap(), base, "{other:?}");
        }
        assert!(base.len() == 64 && base.bytes().all(|b| b.is_ascii_hexdigit()));
    }

    fn scratch(name: &str) -> PathBuf {
        let stamp = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos();
        std::env::temp_dir().join(format!("dewako-{name}-{}-{stamp}", std::process::id()))
    }

    /// Run by the concurrency test in separate processes; does nothing on its own.
    #[test]
    fn allowance_writer_process() {
        let (Ok(dir), Ok(who)) = (std::env::var("DEWAKO_TEST_STORE"), std::env::var("DEWAKO_TEST_WRITER")) else { return };
        for n in 0..50 {
            allow_in(Path::new(&dir), &format!("{who}-{n}")).unwrap();
            allow_in(Path::new(&dir), "shared").unwrap();
        }
    }

    #[test]
    fn allowances_written_by_several_processes_at_once_are_all_kept() {
        let dir = scratch("allowances");
        let exe = std::env::current_exe().unwrap();
        let writers: Vec<_> = (0..6)
            .map(|who| {
                std::process::Command::new(&exe)
                    .args(["protect::tests::allowance_writer_process", "--exact"])
                    .env("DEWAKO_TEST_STORE", &dir)
                    .env("DEWAKO_TEST_WRITER", who.to_string())
                    .stdout(std::process::Stdio::null())
                    .spawn()
                    .unwrap()
            })
            .collect();
        // Threads of this process write and read at the same time.
        std::thread::scope(|s| {
            for who in 6..10 {
                let dir = &dir;
                s.spawn(move || {
                    for n in 0..50 {
                        allow_in(dir, &format!("{who}-{n}")).unwrap();
                        assert!(allowed_in(dir).contains(&format!("{who}-{n}")));
                    }
                });
            }
        });
        for mut w in writers {
            assert!(w.wait().unwrap().success());
        }
        let all = allowed_in(&dir);
        for who in 0..10 {
            for n in 0..50 {
                assert!(all.contains(&format!("{who}-{n}")), "lost {who}-{n}");
            }
        }
        assert_eq!(all.len(), 501);
    }

    #[test]
    fn only_a_clear_answer_confirms_write_protection() {
        assert!(confirmed_readonly(Some(READ_ONLY), Ok(())));
        assert!(confirmed_readonly(None, Err(Some(19))), "hardware write protection");
        assert!(!confirmed_readonly(Some(0), Ok(())));
        assert!(!confirmed_readonly(None, Err(Some(5))), "access denied proves nothing");
        assert!(!confirmed_readonly(None, Err(None)));
        assert!(!confirmed_readonly(Some(OFFLINE), Err(Some(21))));
    }

    #[test]
    fn a_failed_volume_query_is_never_writable() {
        assert_eq!(volume_state(Ok(0)), VolumeState::Writable);
        assert_eq!(volume_state(Ok(0x0008_0000)), VolumeState::ReadOnly);
        for code in [5, 21, 1117, 0] {
            assert_eq!(volume_state(Err(code)), VolumeState::Unknown(code));
        }
        assert_eq!(volume_state(Err(1005)), VolumeState::NoFileSystem);
    }

    #[test]
    fn the_attribute_request_follows_the_documented_structure() {
        let set = attribute_request(READ_ONLY, true);
        assert_eq!(set.len(), 40);
        assert_eq!(set[..4], 40u32.to_le_bytes(), "Version is the size Windows accepts");
        assert_eq!(set[4..8], [0; 4], "not persisted");
        assert_eq!(set[8..16], 2u64.to_le_bytes());
        assert_eq!(set[16..24], 2u64.to_le_bytes(), "only this attribute");
        assert_eq!(set[24..], [0; 16]);
        let clear = attribute_request(OFFLINE, false);
        assert_eq!((&clear[8..16], &clear[16..24]), (&0u64.to_le_bytes()[..], &1u64.to_le_bytes()[..]));
    }

    #[test]
    fn an_offline_or_unconfirmed_disk_is_read_only_until_allowed() {
        // winpe, slow, protected, allowed
        assert!(needs_allowance(true, false, false, false), "offline or online, not confirmed protected");
        assert!(needs_allowance(true, true, true, false), "a disk that did not answer counts as unconfirmed");
        assert!(!needs_allowance(true, false, true, false), "confirmed protected: already read-only by the kernel");
        assert!(!needs_allowance(true, false, false, true), "allowed");
        assert!(!needs_allowance(false, true, false, false), "not the recovery environment");
    }

    #[test]
    fn a_disk_that_answered_nothing_closes_the_volumes_that_name_it() {
        let closed = closed_set(&[(0, false), (1, true)], [0, 1, 7, 7]);
        assert_eq!(closed, HashSet::from([1, 7]));
        assert!(!may_open(&[7], &closed, false));
        assert!(may_open(&[0], &closed, false));
    }

    #[test]
    fn volumes_are_opened_only_on_disks_known_to_be_safe() {
        let closed = HashSet::from([2]);
        assert!(may_open(&[0], &closed, false));
        assert!(!may_open(&[2], &closed, false));
        assert!(!may_open(&[0, 2], &closed, false), "a spanned volume needs every disk");
        assert!(!may_open(&[], &closed, false), "a volume on no known disk stays closed");
        assert!(may_open(&[], &closed, true), "the recovery DVD stays usable");
    }
}
