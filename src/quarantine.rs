//! Cleaning never deletes straight away by default. Items are renamed into a quarantine
//! folder on the same drive (instant, no copying), recorded in a manifest, and can be put
//! back with `restore`. Space is freed when a batch is purged.

use crate::paths;
use crate::rules::Item;
use anyhow::{bail, Context, Result};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use std::fs;
use std::path::{Path, PathBuf};

#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum State {
    Stored,
    Restored,
    Purged,
}

#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct Entry {
    pub original: PathBuf,
    pub stored: PathBuf,
    pub bytes: u64,
    pub rule: String,
    pub label: String,
    pub state: State,
}

#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct Batch {
    pub id: String,
    pub created: DateTime<Utc>,
    pub entries: Vec<Entry>,
}

impl Batch {
    pub fn stored_bytes(&self) -> u64 {
        self.entries.iter().filter(|e| e.state == State::Stored).map(|e| e.bytes).sum()
    }
    pub fn stored_count(&self) -> usize {
        self.entries.iter().filter(|e| e.state == State::Stored).count()
    }
}

#[derive(Default, Debug)]
pub struct Outcome {
    pub done: usize,
    pub bytes: u64,
    pub failed: Vec<(PathBuf, String)>,
    pub batch: Option<String>,
}

/// Where manifests live, and the store for paths on the same drive as the data dir.
pub fn index_dir(home: &Path) -> PathBuf {
    home.join("quarantine")
}

/// A store on the same volume as `p`, so a rename suffices.
fn store_for(home: &Path, p: &Path) -> PathBuf {
    if paths::volume(p) == paths::volume(home) {
        index_dir(home).join("store")
    } else {
        let mut root = PathBuf::new();
        for c in p.components().take(2) {
            root.push(c.as_os_str()); // drive prefix + root dir
        }
        root.join(".whatgrew-quarantine")
    }
}

/// Every path of every item must sit strictly inside its item's root and not be a protected folder.
pub fn check(item: &Item) -> Result<()> {
    if !item.cleanable {
        bail!("'{}' is information only; use the listed command instead", item.label);
    }
    for p in &item.paths {
        if paths::is_protected(p) {
            bail!("refusing to touch protected path {}", p.display());
        }
        if !paths::is_within(p, &item.root) {
            bail!("{} is not inside {}", p.display(), item.root.display());
        }
    }
    Ok(())
}

fn unique_id(home: &Path) -> String {
    let base = Utc::now().format("%Y%m%d-%H%M%S").to_string();
    let dir = index_dir(home);
    let mut id = base.clone();
    let mut n = 1;
    while dir.join(format!("{id}.json")).exists() {
        n += 1;
        id = format!("{base}-{n}");
    }
    id
}

fn save(home: &Path, b: &Batch) -> Result<()> {
    let d = index_dir(home);
    fs::create_dir_all(&d)?;
    fs::write(d.join(format!("{}.json", b.id)), serde_json::to_vec_pretty(b)?)?;
    Ok(())
}

/// Move items into quarantine. Paths in use (locked) are skipped and reported.
pub fn quarantine(home: &Path, items: &[(&str, &Item)]) -> Result<Outcome> {
    for (_, it) in items {
        check(it)?;
    }
    let id = unique_id(home);
    let mut batch = Batch { id: id.clone(), created: Utc::now(), entries: vec![] };
    let mut out = Outcome { batch: Some(id.clone()), ..Default::default() };
    let mut n = 0usize;
    for (rule, it) in items {
        for p in &it.paths {
            n += 1;
            let store = store_for(home, p).join(&id);
            let name = p.file_name().unwrap_or_default().to_string_lossy();
            let dest = store.join(format!("{n:05}-{name}"));
            let bytes = if it.paths.len() == 1 { it.bytes } else { crate::size::measure(p).bytes };
            let res = fs::create_dir_all(&store).and_then(|_| fs::rename(p, &dest));
            match res {
                Ok(()) => {
                    out.done += 1;
                    out.bytes += bytes;
                    batch.entries.push(Entry {
                        original: p.clone(),
                        stored: dest,
                        bytes,
                        rule: rule.to_string(),
                        label: it.label.clone(),
                        state: State::Stored,
                    });
                }
                Err(e) => out.failed.push((p.clone(), e.to_string())),
            }
        }
    }
    if !batch.entries.is_empty() {
        save(home, &batch)?;
        crate::activity::log(home, "removed", out.bytes, out.done);
    } else {
        out.batch = None;
    }
    Ok(out)
}

/// Delete items immediately, without quarantine.
pub fn delete_now(items: &[(&str, &Item)]) -> Result<Outcome> {
    for (_, it) in items {
        check(it)?;
    }
    let mut out = Outcome::default();
    for (_, it) in items {
        for p in &it.paths {
            let bytes = crate::size::measure(p).bytes;
            match remove(p) {
                Ok(()) => {
                    out.done += 1;
                    out.bytes += bytes;
                }
                Err(e) => out.failed.push((p.clone(), e.to_string())),
            }
        }
    }
    Ok(out)
}

/// Remove a file or tree, clearing read-only flags if the first attempt is refused
/// (Go module caches and git objects are read-only).
pub fn remove(p: &Path) -> std::io::Result<()> {
    let md = fs::symlink_metadata(p)?;
    let first = if md.is_dir() { fs::remove_dir_all(p) } else { fs::remove_file(p) };
    if first.is_ok() {
        return first;
    }
    clear_readonly(p);
    if md.is_dir() {
        fs::remove_dir_all(p)
    } else {
        fs::remove_file(p)
    }
}

#[allow(clippy::permissions_set_readonly_false)]
fn clear_readonly(p: &Path) {
    if let Ok(md) = fs::symlink_metadata(p) {
        let mut perm = md.permissions();
        if perm.readonly() {
            perm.set_readonly(false);
            let _ = fs::set_permissions(p, perm);
        }
        if md.is_dir() && !md.file_type().is_symlink() {
            for e in fs::read_dir(p).into_iter().flatten().flatten() {
                clear_readonly(&e.path());
            }
        }
    }
}

pub fn list(home: &Path) -> Vec<Batch> {
    let mut v: Vec<Batch> = fs::read_dir(index_dir(home))
        .into_iter()
        .flatten()
        .flatten()
        .filter(|e| e.path().extension().is_some_and(|x| x == "json"))
        .filter_map(|e| serde_json::from_slice(&fs::read(e.path()).ok()?).ok())
        .collect();
    v.sort_by_key(|b| std::cmp::Reverse(b.created));
    v
}

fn load(home: &Path, id: &str) -> Result<Batch> {
    let p = index_dir(home).join(format!("{id}.json"));
    let bytes = fs::read(&p).with_context(|| format!("no quarantine batch '{id}'"))?;
    Ok(serde_json::from_slice(&bytes)?)
}

/// Put a batch back where it came from. If something now exists at the original path
/// (the tool recreated its cache), the item is restored next to it with a suffix.
pub fn restore(home: &Path, id: &str) -> Result<Outcome> {
    let mut b = load(home, id)?;
    let mut out = Outcome { batch: Some(id.into()), ..Default::default() };
    for e in b.entries.iter_mut().filter(|e| e.state == State::Stored) {
        let mut target = e.original.clone();
        if target.exists() {
            let name = format!("{}.restored-{id}", target.file_name().unwrap_or_default().to_string_lossy());
            target.set_file_name(name);
        }
        let res = match target.parent() {
            Some(parent) => fs::create_dir_all(parent).and_then(|_| fs::rename(&e.stored, &target)),
            None => fs::rename(&e.stored, &target),
        };
        match res {
            Ok(()) => {
                e.state = State::Restored;
                out.done += 1;
                out.bytes += e.bytes;
            }
            Err(err) => out.failed.push((e.stored.clone(), err.to_string())),
        }
    }
    finish(home, &b)?;
    crate::activity::log(home, "put back", out.bytes, out.done);
    let back: Vec<PathBuf> = b.entries.iter().filter(|e| e.state == State::Restored).map(|e| e.original.clone()).collect();
    remember_kept(home, &back);
    Ok(out)
}

// ---------- things you put back are not suggested again ----------

fn kept_file(home: &Path) -> PathBuf {
    home.join("kept.json")
}

/// Paths you put back from the Undo box (by path key), with when. Forgotten after a year.
pub fn kept(home: &Path) -> std::collections::HashMap<String, chrono::DateTime<Utc>> {
    let mut m: std::collections::HashMap<String, chrono::DateTime<Utc>> =
        fs::read(kept_file(home)).ok().and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_default();
    m.retain(|_, t| Utc::now() - *t < chrono::Duration::days(365));
    m
}

fn remember_kept(home: &Path, back: &[PathBuf]) {
    if back.is_empty() {
        return;
    }
    let mut m = kept(home);
    for p in back {
        m.insert(crate::paths::key(p), Utc::now());
    }
    if let Ok(b) = serde_json::to_vec(&m) {
        let _ = fs::write(kept_file(home), b);
    }
}

/// Unsuggest items that contain something you put back, and say why.
pub fn apply_kept(kept: &std::collections::HashMap<String, chrono::DateTime<Utc>>, f: &mut crate::rules::Found) {
    if kept.is_empty() {
        return;
    }
    for i in f.items.iter_mut() {
        if let Some(t) = i.paths.iter().find_map(|p| kept.get(&crate::paths::key(p))) {
            i.suggested = false;
            let when = t.with_timezone(&chrono::Local).format("%d %b");
            i.note = Some(format!("you put this back on {when}, so it is no longer suggested"));
        }
    }
}

/// Permanently delete what a batch still holds.
pub fn purge(home: &Path, id: &str) -> Result<Outcome> {
    let mut b = load(home, id)?;
    let mut out = Outcome { batch: Some(id.into()), ..Default::default() };
    for e in b.entries.iter_mut().filter(|e| e.state == State::Stored) {
        match remove(&e.stored) {
            Ok(()) => {
                e.state = State::Purged;
                out.done += 1;
                out.bytes += e.bytes;
            }
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => e.state = State::Purged,
            Err(err) => out.failed.push((e.stored.clone(), err.to_string())),
        }
    }
    finish(home, &b)?;
    crate::activity::log(home, "emptied", out.bytes, out.done);
    Ok(out)
}

/// Save the manifest, or drop it and its empty store folders once nothing is left stored.
fn finish(home: &Path, b: &Batch) -> Result<()> {
    if b.stored_count() > 0 {
        return save(home, b);
    }
    let _ = fs::remove_file(index_dir(home).join(format!("{}.json", b.id)));
    for e in &b.entries {
        if let Some(store) = e.stored.parent() {
            let _ = fs::remove_dir(store); // only succeeds when empty
        }
    }
    Ok(())
}

/// Purge every batch older than `age`.
pub fn purge_older(home: &Path, age: std::time::Duration) -> Result<Outcome> {
    let cutoff = Utc::now() - chrono::Duration::from_std(age)?;
    let mut total = Outcome::default();
    for b in list(home).into_iter().filter(|b| b.created < cutoff) {
        let o = purge(home, &b.id)?;
        total.done += o.done;
        total.bytes += o.bytes;
        total.failed.extend(o.failed);
    }
    Ok(total)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn item(root: &Path, ps: Vec<PathBuf>) -> Item {
        Item {
            label: "test".into(),
            root: root.to_path_buf(),
            paths: ps,
            bytes: 10,
            files: 1,
            newest: None,
            cleanable: true,
            note: None,
            suggested: false,
        }
    }

    #[test]
    fn quarantine_restore_purge_cycle() {
        let home = tempfile::tempdir().unwrap();
        // The cache must be on the same volume as `home` for the rename; tempdirs are.
        let cache_parent = tempfile::tempdir().unwrap();
        let cache = cache_parent.path().join("x").join("cache");
        fs::create_dir_all(cache.join("pkg")).unwrap();
        fs::write(cache.join("pkg/a.whl"), b"0123456789").unwrap();

        let it = item(&cache, vec![cache.join("pkg")]);
        let o = quarantine(home.path(), &[("pip", &it)]).unwrap();
        assert_eq!(o.done, 1, "{:?}", o.failed);
        assert!(!cache.join("pkg").exists());
        assert!(cache.exists(), "the root folder itself is kept");
        let id = o.batch.unwrap();
        assert_eq!(list(home.path())[0].stored_bytes(), 10);

        // The tool recreated its folder meanwhile: restore must not overwrite it.
        fs::create_dir_all(cache.join("pkg")).unwrap();
        let r = restore(home.path(), &id).unwrap();
        assert_eq!(r.done, 1);
        let restored = cache.join(format!("pkg.restored-{id}"));
        assert_eq!(fs::read(restored.join("a.whl")).unwrap(), b"0123456789");
        assert!(list(home.path()).is_empty(), "fully restored batches are dropped");

        // What you put back is remembered and no longer suggested.
        let mut again = item(&cache, vec![cache.join("pkg")]);
        again.suggested = true;
        let mut f = crate::rules::Found { rule: crate::rules::find_rule("pip").unwrap(), roots: vec![], items: vec![again] };
        apply_kept(&kept(home.path()), &mut f);
        assert!(!f.items[0].suggested);
        assert!(f.items[0].note.as_deref().unwrap().contains("put this back"));

        // Quarantine again and purge.
        let it2 = item(&cache, vec![restored.clone()]);
        let id2 = quarantine(home.path(), &[("pip", &it2)]).unwrap().batch.unwrap();
        let p = purge(home.path(), &id2).unwrap();
        assert_eq!(p.done, 1);
        assert!(list(home.path()).is_empty());
        assert!(!restored.exists());
    }

    #[test]
    fn refuses_paths_outside_root_or_protected() {
        let home = tempfile::tempdir().unwrap();
        let a = tempfile::tempdir().unwrap();
        let b = tempfile::tempdir().unwrap();
        fs::write(b.path().join("f"), b"x").unwrap();
        let bad = item(a.path(), vec![b.path().join("f")]);
        assert!(quarantine(home.path(), &[("x", &bad)]).is_err());
        assert!(b.path().join("f").exists());

        let shallow = item(Path::new("/"), vec![PathBuf::from("/tmp")]);
        assert!(check(&shallow).is_err());

        let mut info = item(a.path(), vec![a.path().join("q")]);
        info.cleanable = false;
        assert!(check(&info).is_err());
    }

    #[test]
    fn purge_handles_readonly_files() {
        let home = tempfile::tempdir().unwrap();
        let parent = tempfile::tempdir().unwrap();
        let root = parent.path().join("gomod");
        fs::create_dir_all(root.join("m")).unwrap();
        let f = root.join("m/ro.txt");
        fs::write(&f, b"x").unwrap();
        let mut perm = fs::metadata(&f).unwrap().permissions();
        perm.set_readonly(true);
        fs::set_permissions(&f, perm).unwrap();
        let it = item(&root, vec![root.join("m")]);
        let id = quarantine(home.path(), &[("go", &it)]).unwrap().batch.unwrap();
        let p = purge(home.path(), &id).unwrap();
        assert!(p.failed.is_empty(), "{:?}", p.failed);
    }
}
