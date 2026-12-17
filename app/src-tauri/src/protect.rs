//! Write protection in the recovery environment, failing closed: a volume is only opened
//! when its disk is confirmed write-protected, or the person allowed writing to it.
//! Opening a volume mounts it, and NTFS writes when it is mounted.

use std::collections::HashSet;
use std::io;
use std::path::PathBuf;

/// What Windows says about a disk right now.
pub struct State {
    pub offline: bool,
    pub readonly: bool,
    pub id: String,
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
    if allowed.contains(&now.id) {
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

/// Kept on the RAM disk: shared by the suite's programs and gone at restart.
fn allowed_file() -> PathBuf {
    let drive = std::env::var("SystemDrive").unwrap_or_else(|_| "X:".into());
    PathBuf::from(format!(r"{drive}\dewako-allowed-writing.txt"))
}

/// What one disk is recorded as: its number, serial and size. Nothing from the partition
/// table, which a restore or clone rewrites while the disk is being written: the disk
/// must stay allowed through that. Two blank disks of one size differ by number.
pub fn key(number: u32, serial: &str, size: u64) -> String {
    format!("{number}:{}:{size}", serial.trim())
}

/// The disks the person allowed writing to since the restart.
pub fn allowed() -> HashSet<String> {
    std::fs::read_to_string(allowed_file()).map(|t| t.lines().map(String::from).collect()).unwrap_or_default()
}

pub fn allow(id: &str) -> io::Result<()> {
    let mut list = allowed();
    list.insert(id.to_string());
    std::fs::write(allowed_file(), list.into_iter().collect::<Vec<_>>().join("\n"))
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
    }

    impl DiskControl for Fake {
        fn state(&mut self) -> Option<State> {
            (!self.missing).then(|| State { offline: self.offline, readonly: self.readonly, id: "disk-a".into() })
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
        let mut disk = Fake::default();
        assert_eq!(protect(&mut disk, &HashSet::from(["disk-a".to_string()])), Some(Protection::Allowed));
        assert!(!disk.readonly);
        assert_eq!(run(Fake { missing: true, ..Fake::default() }).0, None);
    }

    #[test]
    fn disks_are_allowed_one_at_a_time_whatever_is_written_to_them() {
        let size = 2_306_867_200;
        assert_ne!(key(1, "", size), key(2, "", size), "two blank disks of one size");
        assert_ne!(key(1, "AAA", size), key(1, "BBB", size));
        assert_ne!(key(1, "AAA", size), key(1, "AAA", size + 512));
        assert_eq!(key(1, " AAA ", size), key(1, "AAA", size));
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
