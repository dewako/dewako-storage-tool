//! What clones leave behind on this computer: a journal of the clone running now, so an
//! interrupted one is reported after a restart, and baselines of finished disk clones,
//! which an update checks before it trusts a target to be the earlier copy.
//!
//! Both are small JSON files in the app's folder under %LOCALAPPDATA%.
use serde::{Deserialize, Serialize};
use std::path::PathBuf;

#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq)]
pub struct Entry {
    /// "disk" or "partition".
    pub operation: String,
    /// "smart", "exact" or "update".
    pub mode: String,
    pub title: String,
    pub source: u32,
    pub target: u32,
    /// The source disk as the app identifies it: serial, size and partition table ID.
    pub source_identity: String,
    /// The target's serial and size: its partition table ID changes with the copy.
    pub target_hardware: String,
    /// The target's partition table ID after the copy, once finished.
    pub target_table: String,
    /// Seconds since 1970.
    pub started: u64,
    pub updated: u64,
    /// "running", "finished", "cancelled" or "failed".
    pub state: String,
    pub done: u64,
    pub total: u64,
    pub message: String,
}

pub fn now() -> u64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0)
}

fn folder() -> Option<PathBuf> {
    if let Ok(dir) = std::env::var("DEWAKO_JOURNAL_DIR") {
        return Some(PathBuf::from(dir));
    }
    // Installed Windows: %LOCALAPPDATA%\Dewako Storage Tool; WinPE: the chosen disk.
    crate::environment::data_dir().ok()
}

/// Writes `data` to `name` through a temporary file, so a crash never leaves half a file.
fn save(name: &str, data: &impl Serialize) -> std::io::Result<()> {
    let dir = folder().ok_or_else(|| std::io::Error::other("no app data folder"))?;
    std::fs::create_dir_all(&dir)?;
    let temporary = dir.join(format!("{name}.new"));
    let text = serde_json::to_vec_pretty(data).map_err(std::io::Error::other)?;
    {
        use std::io::Write;
        let mut file = std::fs::File::create(&temporary)?;
        file.write_all(&text)?;
        file.sync_all()?;
    }
    std::fs::rename(temporary, dir.join(name))
}

fn load<T: for<'a> Deserialize<'a>>(name: &str) -> Option<T> {
    serde_json::from_slice(&std::fs::read(folder()?.join(name)).ok()?).ok()
}

/// Records the clone running now.
pub fn write(entry: &Entry) {
    let _ = save("clone-journal.json", entry);
    // The recovery log gets each clone's start and end, not every progress save.
    static LAST: std::sync::Mutex<(u64, String)> = std::sync::Mutex::new((0, String::new()));
    let mut last = LAST.lock().unwrap_or_else(|p| p.into_inner());
    if *last != (entry.started, entry.state.clone()) {
        *last = (entry.started, entry.state.clone());
        let event = if entry.state == "running" { "operation-start" } else { "operation-end" };
        crate::environment::log(event, serde_json::json!({ "type": "clone", "status": entry.state, "clone": entry }));
    }
}

pub fn read() -> Option<Entry> {
    load("clone-journal.json")
}

/// The baselines of finished disk clones, newest last.
pub fn baselines() -> Vec<Entry> {
    load("clone-baselines.json").unwrap_or_default()
}

/// Keeps `entry` as the baseline for its source and target, replacing an older one.
pub fn remember(entry: &Entry) {
    let mut all = baselines();
    all.retain(|b| !(b.source_identity == entry.source_identity && b.target_hardware == entry.target_hardware));
    all.push(entry.clone());
    let keep = all.len().saturating_sub(50);
    let _ = save("clone-baselines.json", &all[keep..].to_vec());
}

/// Whether `target` may be updated from `source`: a finished clone between these two
/// disks is on record and the target's partition table is still the one it left, or
/// a clone between them was interrupted. Says why not otherwise.
pub fn may_update(source_identity: &str, target_hardware: &str, target_table: &str) -> Result<String, String> {
    let earlier = baselines()
        .into_iter()
        .rev()
        .find(|b| b.source_identity == source_identity && b.target_hardware == target_hardware);
    if let Some(b) = &earlier {
        if b.target_table == target_table {
            return Ok(format!("the clone finished {}", age(b.updated)));
        }
    }
    if let Some(j) = read() {
        if j.state != "finished" && j.source_identity == source_identity && j.target_hardware == target_hardware {
            return Ok(format!("the clone that stopped {}", age(j.updated)));
        }
    }
    Err(match earlier {
        Some(_) => "The target's partition table changed since the last clone onto it, so it is not that copy any more. Use Smart or Exact.".into(),
        None => "There is no earlier clone of this disk onto that one to update. Use Smart or Exact.".into(),
    })
}

fn age(at: u64) -> String {
    let minutes = now().saturating_sub(at) / 60;
    match minutes {
        0..2 => "just now".into(),
        2..120 => format!("{minutes} minutes ago"),
        120..2880 => format!("{} hours ago", minutes / 60),
        _ => format!("{} days ago", minutes / 1440),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn journal_and_baselines_decide_what_may_be_updated() {
        let dir = std::env::temp_dir().join(format!("dewako-journal-{}", std::process::id()));
        // SAFETY: tests that use this folder do not run alongside other env changes.
        unsafe { std::env::set_var("DEWAKO_JOURNAL_DIR", &dir) };
        let _ = std::fs::remove_dir_all(&dir);
        assert!(may_update("s", "t", "x").unwrap_err().contains("no earlier clone"));
        let mut e = Entry { source_identity: "s".into(), target_hardware: "t".into(), state: "running".into(),
            updated: now(), ..Entry::default() };
        write(&e);
        assert_eq!(read().unwrap(), e);
        assert!(may_update("s", "t", "x").unwrap().contains("stopped"));
        assert!(may_update("s", "other", "x").is_err());
        e.state = "finished".into();
        e.target_table = "new-id".into();
        write(&e);
        remember(&e);
        assert!(may_update("s", "t", "new-id").unwrap().contains("finished"));
        assert!(may_update("s", "t", "changed").unwrap_err().contains("changed"));
        remember(&e);
        assert_eq!(baselines().len(), 1);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
