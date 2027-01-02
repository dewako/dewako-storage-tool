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
    /// Whether this disk must stay offline because another one has its disk ID.
    fn held(&mut self) -> bool;
}

#[derive(Debug, PartialEq)]
pub enum Protection {
    /// Online and confirmed write-protected.
    Protected,
    /// Offline because another connected disk has the same disk ID.
    Duplicate,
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
    // Online while protected, Windows cannot give a copy an ID of its own and shows it
    // with no size and no partitions. So it stays offline, where it can still be read.
    if disk.held() {
        let offline = now.offline || disk.set_offline(true).is_ok();
        let _ = now.readonly || disk.set_readonly(true).is_ok();
        return Some(if offline { Protection::Duplicate } else { Protection::Unprotected });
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

/// What decides whether two disks are taken for the same one.
pub struct Table {
    pub number: u32,
    /// Partition style and disk ID (GPT GUID or MBR signature); None if it cannot be
    /// read. Serial numbers and sizes play no part: Windows goes by this ID alone.
    pub id: Option<(&'static str, String)>,
    pub offline: bool,
}

/// Whether the disk `me` stays offline. Of the disks sharing an ID, one that is already
/// online keeps its place; if none is, the lowest number goes first. The answer does not
/// change while another program has a disk offline for a moment. A disk whose ID cannot
/// be read is held: it might be a copy.
pub fn held_for_twin(me: &Table, others: &[Table]) -> bool {
    let Some((style, id)) = &me.id else { return me.offline };
    // A blank or uninitialised disk has no ID to clash with.
    if id.is_empty() || id == "0" {
        return false;
    }
    others
        .iter()
        .filter(|o| o.number != me.number && o.id.as_ref().is_some_and(|(s, i)| s == style && i.eq_ignore_ascii_case(id)))
        .any(|o| if me.offline { !o.offline || o.number < me.number } else { !o.offline && o.number < me.number })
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

/// The write gate's decision. Outside the recovery environment Windows is in charge;
/// inside it only the very device the person allowed is written, and a device that
/// cannot be identified never.
pub fn may_write(winpe: bool, identity: Option<&str>, allowed: &HashSet<String>) -> bool {
    !winpe || identity.is_some_and(|id| allowed.contains(id))
}

/// Whether Windows' formatter, which opens a volume by its letter and so cannot be tied to
/// the disk that was allowed, may be used. Not in the recovery environment.
pub fn formatter_offered(winpe: bool) -> Result<(), &'static str> {
    if winpe {
        Err("Windows' formatter cannot be tied to the disk you allowed, so it is not used in the recovery environment. This partition cannot be formatted here.")
    } else {
        Ok(())
    }
}

/// Whether chkdsk may repair a volume. It opens the volume by its letter and writes to it
/// on its own, so it cannot be tied to the disk that was allowed. Not in the recovery
/// environment; the read-only check is offered everywhere.
pub fn repair_offered(winpe: bool) -> Result<(), &'static str> {
    if winpe {
        Err("Repairing a file system with chkdsk is not done in the recovery environment: it cannot be tied to the disk you allowed. Copy off anything important first, then repair the volume in an installed Windows.")
    } else {
        Ok(())
    }
}

/// Test only: forgets every allowance, as a replaced disk looks to the check.
#[cfg(test)]
pub fn revoke_all() {
    if let Ok(entries) = std::fs::read_dir(store()) {
        for e in entries.flatten() {
            let _ = std::fs::remove_file(e.path());
        }
    }
}

/// What each authorized handle was authorized on: the device's name and its media count.
/// Kept for each handle, so a newer authorization of the same device does not vouch for
/// an older one.
pub struct Records(std::collections::BTreeMap<usize, (String, u32)>);

impl Records {
    #[allow(clippy::new_without_default)]
    pub const fn new() -> Self {
        Records(std::collections::BTreeMap::new())
    }

    /// Records `handle` as just authorized. One that cannot be described loses its record.
    pub fn note(&mut self, handle: usize, device: Option<&str>, count: Option<u32>) {
        match (device, count) {
            (Some(device), Some(count)) => self.0.insert(handle, (device.to_string(), count)),
            _ => self.0.remove(&handle),
        };
    }

    /// A duplicated handle carries what its original was authorized on, and nothing else.
    pub fn copy(&mut self, from: usize, to: usize) {
        match self.0.get(&from).cloned() {
            Some(record) => self.0.insert(to, record),
            None => self.0.remove(&to),
        };
    }

    /// Whether writing through `handle` may go on. Anything unknown says no.
    pub fn unchanged(&self, handle: usize, device: Option<&str>, count: Option<u32>) -> bool {
        self.0.get(&handle).is_some_and(|(d, c)| device == Some(d.as_str()) && count == Some(*c))
    }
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
        held: bool,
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
        fn held(&mut self) -> bool {
            self.held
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
    fn a_held_copy_ends_offline_and_read_only_and_is_never_brought_online() {
        for (offline, readonly) in [(true, false), (true, true), (false, false), (false, true)] {
            let disk = Fake { offline, readonly, held: true, fail_online: true, ..Fake::default() };
            assert_eq!(run(disk), (Some(Protection::Duplicate), true, true), "offline {offline}, read-only {readonly}");
        }
        // Refusing to go offline is reported, not taken for held.
        let stuck = Fake { held: true, fail_offline: true, ..Fake::default() };
        assert_eq!(run(stuck).0, Some(Protection::Unprotected));
    }

    #[test]
    fn an_allowed_copy_is_left_offline_and_the_allowance_is_its_own() {
        let mut copy = Fake { offline: true, held: true, id: Some("copy".into()), ..Fake::default() };
        assert_eq!(protect(&mut copy, &HashSet::from(["copy".to_string()])), Some(Protection::Allowed));
        assert!(copy.offline && !copy.readonly, "nothing was touched");
        // Its twin has another device, so another identity: the allowance does not carry.
        let mut other = Fake { offline: true, held: true, id: Some("original".into()), ..Fake::default() };
        assert_eq!(protect(&mut other, &HashSet::from(["copy".to_string()])), Some(Protection::Duplicate));
    }

    const GPT_A: &str = "{8b26af0b-d813-4a72-aee1-58ddb2e1bf4b}";

    fn table(number: u32, style: &'static str, id: &str, offline: bool) -> Table {
        Table { number, id: Some((style, id.to_string())), offline }
    }

    /// Processes disks in number order, as `mount_read_only` does, and returns which
    /// stayed offline.
    fn start_up(mut disks: Vec<Table>) -> Vec<u32> {
        for i in 0..disks.len() {
            let held = held_for_twin(&disks[i], &disks);
            disks[i].offline = held;
        }
        disks.iter().filter(|d| d.offline).map(|d| d.number).collect()
    }

    #[test]
    fn of_disks_sharing_an_id_only_one_comes_online() {
        assert_eq!(start_up(vec![table(1, "GPT", GPT_A, true), table(2, "GPT", &GPT_A.to_uppercase(), true)]), [2]);
        assert_eq!(start_up(vec![table(0, "MBR", "1234567", true), table(3, "MBR", "1234567", true)]), [3]);
        assert_eq!(start_up(vec![table(1, "GPT", GPT_A, true), table(2, "GPT", GPT_A, true), table(3, "GPT", GPT_A, true)]), [2, 3]);
        // Different IDs, or the same digits in another style, are not copies.
        assert_eq!(start_up(vec![table(1, "MBR", "1", true), table(2, "MBR", "2", true), table(3, "GPT", "1", true)]), Vec::<u32>::new());
    }

    #[test]
    fn blank_disks_of_one_size_and_no_serial_are_not_copies_of_each_other() {
        // Serial and size are not part of the comparison; uninitialised disks have no ID.
        let blank = |n| table(n, "RAW", "", true);
        let unsigned = |n| table(n, "MBR", "0", true);
        assert_eq!(start_up(vec![blank(1), blank(2), unsigned(3), unsigned(4)]), Vec::<u32>::new());
    }

    #[test]
    fn a_disk_number_taken_over_by_a_copy_does_not_displace_the_online_disk() {
        // Disk 2 is online; a copy arrives under the lower, freed number 1.
        let both = [table(2, "GPT", GPT_A, false), table(1, "GPT", GPT_A, true)];
        assert!(held_for_twin(&both[1], &both));
        assert!(!held_for_twin(&both[0], &both));
    }

    #[test]
    fn replacing_or_removing_a_disk_releases_or_holds_by_what_is_there_now() {
        // The original is pulled: the held copy is alone and may come online.
        assert_eq!(start_up(vec![table(2, "GPT", GPT_A, true)]), Vec::<u32>::new());
        // While another program has the first disk offline for a moment, the second
        // still waits behind it.
        let moment = [table(1, "GPT", GPT_A, true), table(2, "GPT", GPT_A, true)];
        assert!(held_for_twin(&moment[1], &moment));
        assert!(!held_for_twin(&moment[0], &moment));
        // A table that cannot be read leaves an offline disk where it is.
        let unread = Table { number: 1, id: None, offline: true };
        assert!(held_for_twin(&unread, &[]));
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
    fn only_the_very_device_that_was_allowed_may_be_written() {
        let original = identity(Some(r"\Device\Harddisk2\DR5"), Some(1), "S1", 500).unwrap();
        let allowed = HashSet::from([original.clone()]);
        assert!(may_write(true, Some(&original), &allowed));
        // A replacement with the same number, serial, size and even content has another
        // device object; so has the same disk plugged in again.
        for device in [r"\Device\Harddisk2\DR6", r"\Device\Harddisk3\DR7"] {
            assert!(!may_write(true, identity(Some(device), Some(1), "S1", 500).as_deref(), &allowed));
        }
        assert!(!may_write(true, None, &allowed), "not identifiable");
        assert!(may_write(false, None, &HashSet::new()), "installed Windows is not gated here");
    }

    #[test]
    fn a_changed_or_unreadable_medium_stops_writing() {
        let mut records = Records::new();
        assert!(!records.unchanged(1, Some("d"), Some(3)), "a handle never authorized");
        records.note(1, Some("d"), Some(3));
        assert!(records.unchanged(1, Some("d"), Some(3)));
        assert!(!records.unchanged(1, Some("d"), Some(4)), "another card in the reader");
        assert!(!records.unchanged(1, Some("d"), None), "no medium, or no answer");
        assert!(!records.unchanged(1, None, Some(3)), "Windows will not name the device");
        assert!(!records.unchanged(1, Some("e"), Some(3)), "the handle value was reused");
        records.note(1, None, Some(3));
        assert!(!records.unchanged(1, Some("d"), Some(3)), "an undescribed authorization vouches for nothing");
    }

    #[test]
    fn windows_formatter_is_not_used_in_the_recovery_environment() {
        assert!(formatter_offered(false).is_ok());
        assert!(formatter_offered(true).is_err());
        // chkdsk's repair is opened by letter too.
        assert!(repair_offered(false).is_ok());
        assert!(repair_offered(true).unwrap_err().contains("not done in the recovery environment"));
    }

    #[test]
    fn a_newer_authorization_does_not_vouch_for_an_older_handle() {
        let mut records = Records::new();
        records.note(1, Some("d"), Some(3));
        records.note(2, Some("d"), Some(4)); // the new card, allowed while handle 1 is open
        assert!(!records.unchanged(1, Some("d"), Some(4)));
        assert!(records.unchanged(2, Some("d"), Some(4)));
        records.copy(1, 5);
        assert!(!records.unchanged(5, Some("d"), Some(4)), "a duplicate is as old as its original");
        records.copy(9, 2);
        assert!(!records.unchanged(2, Some("d"), Some(4)), "copying nothing leaves nothing");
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
