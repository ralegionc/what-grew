//! Snapshots: the size of every big-enough folder under the chosen roots, saved as JSON.

use crate::size;
use anyhow::{Context, Result};
use chrono::{DateTime, NaiveDateTime, Utc};
use serde::{Deserialize, Serialize};
use std::fs;
use std::path::{Path, PathBuf};
use std::time::Instant;

#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct Snapshot {
    pub version: u32,
    pub taken_at: DateTime<Utc>,
    pub min_bytes: u64,
    pub max_depth: usize,
    /// Window for the per-folder `r` (recently written bytes); 0 in old snapshots.
    #[serde(default)]
    pub recent_days: u64,
    pub roots: Vec<RootRec>,
    pub dirs: Vec<Rec>,
}

#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct RootRec {
    pub path: String,
    pub bytes: u64,
    pub files: u64,
    pub errors: u64,
    pub seconds: f64,
    #[serde(default)]
    pub recent: u64,
}

#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct Rec {
    pub p: String,
    pub b: u64,
    /// Bytes in files modified within `recent_days` before the snapshot.
    #[serde(default, skip_serializing_if = "is_zero")]
    pub r: u64,
}

fn is_zero(n: &u64) -> bool {
    *n == 0
}

pub const RECENT_DAYS: u64 = 7;

#[derive(Clone, Debug)]
pub struct SnapInfo {
    pub path: PathBuf,
    pub taken_at: DateTime<Utc>,
}

const STAMP: &str = "%Y%m%d-%H%M%S";

pub fn dir_in(home: &Path) -> PathBuf {
    home.join("snapshots")
}

pub fn take(roots: &[PathBuf], min_bytes: u64, max_depth: usize) -> Snapshot {
    let mut snap = Snapshot {
        version: 1,
        taken_at: Utc::now(),
        min_bytes,
        max_depth,
        recent_days: RECENT_DAYS,
        roots: vec![],
        dirs: vec![],
    };
    let cutoff = std::time::SystemTime::now() - std::time::Duration::from_secs(RECENT_DAYS * 86400);
    let opts = size::WalkOpts { record_min: min_bytes, record_depth: max_depth, recent_after: Some(cutoff) };
    for r in roots {
        let t0 = Instant::now();
        let (t, recs) = size::walk_recording(r, &opts);
        snap.roots.push(RootRec {
            path: r.to_string_lossy().into(),
            bytes: t.bytes,
            files: t.files,
            errors: t.errors,
            seconds: t0.elapsed().as_secs_f64(),
            recent: t.recent,
        });
        snap.dirs.extend(recs.into_iter().map(|d| Rec { p: d.path.to_string_lossy().into(), b: d.bytes, r: d.recent }));
    }
    snap
}

impl Snapshot {
    pub fn save_in(&self, dir: &Path) -> Result<PathBuf> {
        fs::create_dir_all(dir)?;
        let p = dir.join(format!("{}.json", self.taken_at.format(STAMP)));
        fs::write(&p, serde_json::to_vec(self)?).with_context(|| format!("writing {}", p.display()))?;
        Ok(p)
    }

    pub fn load(p: &Path) -> Result<Snapshot> {
        let bytes = fs::read(p).with_context(|| format!("reading {}", p.display()))?;
        Ok(serde_json::from_slice(&bytes)?)
    }

    pub fn total(&self) -> u64 {
        self.roots.iter().map(|r| r.bytes).sum()
    }
}

/// Snapshots in `dir`, oldest first, read from file names only (fast).
pub fn list_in(dir: &Path) -> Vec<SnapInfo> {
    let mut v: Vec<SnapInfo> = fs::read_dir(dir)
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|e| {
            let name = e.file_name().to_string_lossy().to_string();
            let stem = name.strip_suffix(".json")?;
            let t = NaiveDateTime::parse_from_str(stem, STAMP).ok()?.and_utc();
            Some(SnapInfo { path: e.path(), taken_at: t })
        })
        .collect();
    v.sort_by_key(|s| s.taken_at);
    v
}

/// Keep the newest `keep` snapshots; delete older ones. Returns how many were removed.
pub fn prune_in(dir: &Path, keep: usize) -> usize {
    let list = list_in(dir);
    let n = list.len().saturating_sub(keep);
    list.iter().take(n).filter(|s| fs::remove_file(&s.path).is_ok()).count()
}

/// The newest snapshot at least `age` older than `newest`, or else the oldest one.
pub fn pick_base(list: &[SnapInfo], newest: &SnapInfo, age: chrono::Duration) -> Option<SnapInfo> {
    let older: Vec<&SnapInfo> = list.iter().filter(|s| s.taken_at < newest.taken_at).collect();
    older
        .iter()
        .rev()
        .find(|s| newest.taken_at - s.taken_at >= age)
        .or(older.first())
        .map(|s| (*s).clone())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn save_list_prune_roundtrip() {
        let d = tempfile::tempdir().unwrap();
        let data = tempfile::tempdir().unwrap();
        fs::write(data.path().join("f"), vec![1u8; 4096]).unwrap();
        let mut s = take(&[data.path().to_path_buf()], 0, 3);
        for i in 0..3 {
            s.taken_at = Utc::now() - chrono::Duration::days(10 - i);
            s.save_in(d.path()).unwrap();
        }
        let l = list_in(d.path());
        assert_eq!(l.len(), 3);
        assert!(l[0].taken_at < l[2].taken_at);
        let back = Snapshot::load(&l[2].path).unwrap();
        assert_eq!(back.total(), 4096);
        let base = pick_base(&l, &l[2], chrono::Duration::days(2)).unwrap();
        assert_eq!(base.path, l[0].path);
        assert_eq!(prune_in(d.path(), 1), 2);
        assert_eq!(list_in(d.path()).len(), 1);
    }
}
