//! Compare two snapshots and explain the change with as few, as specific folders as possible.
//!
//! Attribution: starting at each root, descend into every child whose own change is at least
//! `min_delta`. A folder is reported when no child explains it, or for the part of its change
//! that its big children do not explain ("elsewhere inside"). This avoids listing
//! `C:\Users\me`, `...\AppData`, `...\Local` and `...\huggingface` for the same 9 GB.

use crate::paths;
use crate::snapshot::Snapshot;
use chrono::{DateTime, Utc};
use serde::Serialize;
use std::collections::HashMap;

#[derive(Serialize, Clone, Copy, Debug, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum ChangeKind {
    /// The folder itself changed and no single subfolder explains it.
    Folder,
    /// Folder appeared (or was below the snapshot threshold before).
    New,
    /// Folder disappeared (or dropped below the threshold).
    Gone,
    /// Change spread across many small items inside this folder.
    Elsewhere,
}

#[derive(Serialize, Clone, Debug)]
pub struct Change {
    pub path: String,
    pub delta: i64,
    pub before: u64,
    pub now: u64,
    pub kind: ChangeKind,
}

#[derive(Serialize, Clone, Debug)]
pub struct RootDelta {
    pub path: String,
    pub before: u64,
    pub now: u64,
    pub delta: i64,
}

#[derive(Serialize, Clone, Debug)]
pub struct Diff {
    pub from: DateTime<Utc>,
    pub to: DateTime<Utc>,
    /// True when built from one snapshot's recent writes rather than two snapshots.
    pub recent: bool,
    pub roots: Vec<RootDelta>,
    pub changes: Vec<Change>,
}

struct Node {
    display: String,
    before: Option<u64>,
    now: Option<u64>,
}

impl Node {
    fn delta(&self) -> i64 {
        self.now.unwrap_or(0) as i64 - self.before.unwrap_or(0) as i64
    }
}

pub fn diff(old: &Snapshot, new: &Snapshot, min_delta: u64) -> Diff {
    let mut nodes: HashMap<String, Node> = HashMap::new();
    for r in &old.dirs {
        nodes
            .entry(paths::key_str(&r.p))
            .or_insert_with(|| Node { display: r.p.clone(), before: None, now: None })
            .before = Some(r.b);
    }
    for r in &new.dirs {
        let n = nodes
            .entry(paths::key_str(&r.p))
            .or_insert_with(|| Node { display: r.p.clone(), before: None, now: None });
        n.now = Some(r.b);
        n.display = r.p.clone();
    }
    let mut roots = vec![];
    let mut root_keys = vec![];
    for nr in &new.roots {
        let k = paths::key_str(&nr.path);
        let Some(or) = old.roots.iter().find(|r| paths::key_str(&r.path) == k) else { continue };
        roots.push(RootDelta {
            path: nr.path.clone(),
            before: or.bytes,
            now: nr.bytes,
            delta: nr.bytes as i64 - or.bytes as i64,
        });
        root_keys.push(k);
    }
    let changes = explain_all(&nodes, &root_keys, min_delta);
    Diff { from: old.taken_at, to: new.taken_at, recent: false, roots, changes }
}

/// Files created in the `recent_days` before a single snapshot, explained the same way.
/// Deletions are invisible here, so this is an upper bound on growth, but it works from
/// the very first snapshot.
pub fn recent(snap: &Snapshot, min_delta: u64) -> Diff {
    let mut nodes: HashMap<String, Node> = HashMap::new();
    for r in &snap.dirs {
        let before = if r.r >= r.b { None } else { Some(r.b - r.r) };
        nodes.insert(paths::key_str(&r.p), Node { display: r.p.clone(), before, now: Some(r.b) });
    }
    let roots: Vec<RootDelta> = snap
        .roots
        .iter()
        .map(|r| RootDelta {
            path: r.path.clone(),
            before: r.bytes.saturating_sub(r.recent),
            now: r.bytes,
            delta: r.recent as i64,
        })
        .collect();
    let root_keys: Vec<String> = snap.roots.iter().map(|r| paths::key_str(&r.path)).collect();
    let changes = explain_all(&nodes, &root_keys, min_delta);
    Diff {
        from: snap.taken_at - chrono::Duration::days(snap.recent_days as i64),
        to: snap.taken_at,
        recent: true,
        roots,
        changes,
    }
}

fn explain_all(nodes: &HashMap<String, Node>, root_keys: &[String], min_delta: u64) -> Vec<Change> {
    let mut children: HashMap<String, Vec<String>> = HashMap::new();
    for k in nodes.keys() {
        if let Some(p) = paths::parent_key(k) {
            if nodes.contains_key(&p) {
                children.entry(p).or_default().push(k.clone());
            }
        }
    }
    let mut changes = vec![];
    for k in root_keys {
        if nodes.contains_key(k) {
            explain(k, nodes, &children, min_delta as i64, &mut changes);
        }
    }
    changes.sort_by_key(|c| std::cmp::Reverse(c.delta.abs()));
    changes
}
fn explain(
    k: &str,
    nodes: &HashMap<String, Node>,
    children: &HashMap<String, Vec<String>>,
    min: i64,
    out: &mut Vec<Change>,
) {
    let node = &nodes[k];
    let big: Vec<&String> = children
        .get(k)
        .map(|v| v.iter().filter(|c| nodes[*c].delta().abs() >= min).collect())
        .unwrap_or_default();
    for c in &big {
        explain(c, nodes, children, min, out);
    }
    let explained: i64 = big.iter().map(|c| nodes[*c].delta()).sum();
    let residual = node.delta() - explained;
    if residual.abs() < min {
        return;
    }
    let kind = if !big.is_empty() {
        ChangeKind::Elsewhere
    } else if node.before.is_none() {
        ChangeKind::New
    } else if node.now.is_none() {
        ChangeKind::Gone
    } else {
        ChangeKind::Folder
    };
    out.push(Change {
        path: node.display.clone(),
        delta: residual,
        before: node.before.unwrap_or(0),
        now: node.now.unwrap_or(0),
        kind,
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::snapshot::{Rec, RootRec};

    fn snap(dirs: &[(&str, u64)]) -> Snapshot {
        Snapshot {
            version: 1,
            taken_at: Utc::now(),
            min_bytes: 0,
            max_depth: 10,
            recent_days: 7,
            roots: vec![RootRec { path: dirs[0].0.into(), bytes: dirs[0].1, files: 0, errors: 0, seconds: 0.0, recent: 0 }],
            dirs: dirs.iter().map(|(p, b)| Rec { p: (*p).into(), b: *b, r: 0 }).collect(),
        }
    }

    #[test]
    fn attributes_growth_to_the_deepest_folder() {
        const G: u64 = 1 << 30;
        let old = snap(&[("/u", 10 * G), ("/u/app", 6 * G), ("/u/app/cache", G), ("/u/docs", 4 * G)]);
        // cache grew 9 GB, docs grew 2 GB spread thinly, a new 3 GB folder appeared.
        let new = snap(&[
            ("/u", 24 * G),
            ("/u/app", 15 * G),
            ("/u/app/cache", 10 * G),
            ("/u/docs", 6 * G),
            ("/u/new", 3 * G),
        ]);
        let d = diff(&old, &new, G / 2);
        assert_eq!(d.roots[0].delta, 14 * G as i64);
        let get = |p: &str| d.changes.iter().find(|c| c.path == p).cloned();
        assert_eq!(get("/u/app/cache").unwrap().delta, 9 * G as i64);
        assert!(get("/u/app").is_none(), "fully explained by its child");
        assert!(get("/u").is_none(), "fully explained by its children");
        assert_eq!(get("/u/docs").unwrap().kind, ChangeKind::Folder);
        assert_eq!(get("/u/new").unwrap().kind, ChangeKind::New);
        let sum: i64 = d.changes.iter().map(|c| c.delta).sum();
        assert_eq!(sum, d.roots[0].delta, "reported changes add up to the root change");
        assert_eq!(d.changes[0].path, "/u/app/cache", "largest first");
    }

    #[test]
    fn residual_is_reported_as_elsewhere() {
        const M: u64 = 1 << 20;
        let old = snap(&[("/r", 100 * M), ("/r/a", 50 * M)]);
        let new = snap(&[("/r", 400 * M), ("/r/a", 250 * M)]);
        let d = diff(&old, &new, 20 * M);
        let r = d.changes.iter().find(|c| c.path == "/r").unwrap();
        assert_eq!(r.kind, ChangeKind::Elsewhere);
        assert_eq!(r.delta, 100 * M as i64);
    }

    #[test]
    fn shrink_and_gone() {
        const M: u64 = 1 << 20;
        let old = snap(&[("/r", 300 * M), ("/r/old", 200 * M)]);
        let new = snap(&[("/r", 100 * M)]);
        let d = diff(&old, &new, 10 * M);
        let g = d.changes.iter().find(|c| c.path == "/r/old").unwrap();
        assert_eq!(g.kind, ChangeKind::Gone);
        assert_eq!(g.delta, -(200 * M as i64));
    }

    #[test]
    fn recent_writes_from_one_snapshot() {
        const M: u64 = 1 << 20;
        let mut s = snap(&[("/u", 1000 * M), ("/u/hf", 600 * M), ("/u/hf/model", 500 * M), ("/u/docs", 400 * M)]);
        s.roots[0].recent = 520 * M;
        for (p, r) in [("/u", 520 * M), ("/u/hf", 500 * M), ("/u/hf/model", 500 * M), ("/u/docs", 20 * M)] {
            s.dirs.iter_mut().find(|d| d.p == p).unwrap().r = r;
        }
        let d = recent(&s, 50 * M);
        assert!(d.recent);
        assert_eq!(d.roots[0].delta, 520 * M as i64);
        assert_eq!(d.changes.len(), 1, "{:?}", d.changes);
        assert_eq!(d.changes[0].path, "/u/hf/model");
        assert_eq!(d.changes[0].kind, ChangeKind::New, "everything in it is recent");
    }
}