//! A short, human-readable record of what whatgrew did: removed, put back, emptied.
//! One JSON object per line in `activity.jsonl`, so a crash never corrupts older lines.

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct Event {
    pub at: DateTime<Utc>,
    /// "removed" (to the Undo box), "put back", "emptied", "deleted" (skipped the Undo box).
    pub what: String,
    pub bytes: u64,
    pub count: usize,
}

fn file(home: &Path) -> PathBuf {
    home.join("activity.jsonl")
}

pub fn log(home: &Path, what: &str, bytes: u64, count: usize) {
    if count == 0 {
        return;
    }
    let e = Event { at: Utc::now(), what: what.into(), bytes, count };
    let _ = fs::create_dir_all(home);
    if let (Ok(mut f), Ok(line)) = (fs::OpenOptions::new().create(true).append(true).open(file(home)), serde_json::to_string(&e)) {
        let _ = writeln!(f, "{line}");
    }
}

/// Oldest first.
pub fn read(home: &Path) -> Vec<Event> {
    fs::read_to_string(file(home))
        .unwrap_or_default()
        .lines()
        .filter_map(|l| serde_json::from_str(l).ok())
        .collect()
}

/// Space actually given back so far (emptied or deleted, not just moved to the Undo box).
pub fn freed(events: &[Event]) -> u64 {
    events.iter().filter(|e| e.what == "emptied" || e.what == "deleted").map(|e| e.bytes).sum()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn log_and_total() {
        let d = tempfile::tempdir().unwrap();
        log(d.path(), "removed", 100, 2);
        log(d.path(), "emptied", 100, 2);
        log(d.path(), "deleted", 5, 1);
        log(d.path(), "put back", 0, 0); // nothing happened, nothing logged
        let ev = read(d.path());
        assert_eq!(ev.len(), 3);
        assert_eq!(freed(&ev), 105);
    }
}