//! Parallel directory sizing. Symlinks and junctions are never followed, and
//! cloud-only placeholder files (OneDrive "online only") are not counted as used space.

use rayon::prelude::*;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::SystemTime;

#[derive(Clone, Copy, Default, Debug)]
pub struct Totals {
    pub bytes: u64,
    pub files: u64,
    pub newest: Option<SystemTime>,
    pub errors: u64,
    /// Bytes in files created after `WalkOpts::recent_after` (0 when not asked).
    pub recent: u64,
}

impl Totals {
    pub fn add(&mut self, o: &Totals) {
        self.bytes += o.bytes;
        self.files += o.files;
        self.errors += o.errors;
        self.recent += o.recent;
        self.newest = max_time(self.newest, o.newest);
    }
}

pub fn max_time(a: Option<SystemTime>, b: Option<SystemTime>) -> Option<SystemTime> {
    match (a, b) {
        (Some(x), Some(y)) => Some(x.max(y)),
        (x, None) => x,
        (None, y) => y,
    }
}

#[derive(Debug, Clone)]
pub struct DirRecord {
    pub path: PathBuf,
    pub bytes: u64,
    pub recent: u64,
}

pub struct WalkOpts {
    /// Record directories at least this big.
    pub record_min: u64,
    /// Record directories at most this deep below the root (root = 0).
    pub record_depth: usize,
    /// Also total the bytes of files created after this time (modified time where creation is unknown).
    pub recent_after: Option<SystemTime>,
}

#[cfg(windows)]
fn counts_on_disk(md: &fs::Metadata) -> bool {
    use std::os::windows::fs::MetadataExt;
    // RECALL_ON_DATA_ACCESS | RECALL_ON_OPEN | OFFLINE: content is not stored locally.
    const CLOUD: u32 = 0x0040_0000 | 0x0004_0000 | 0x0000_1000;
    md.file_attributes() & CLOUD == 0
}

#[cfg(not(windows))]
fn counts_on_disk(_md: &fs::Metadata) -> bool {
    true
}

/// Size of a file or directory tree.
pub fn measure(p: &Path) -> Totals {
    match fs::symlink_metadata(p) {
        Ok(md) if md.is_dir() => walk(p, 0, None).0,
        Ok(md) if md.file_type().is_symlink() => Totals::default(),
        Ok(md) => Totals {
            bytes: if counts_on_disk(&md) { md.len() } else { 0 },
            files: 1,
            newest: md.modified().ok(),
            errors: 0,
            recent: 0,
        },
        Err(_) => match crate::paths::file_size(p) {
            Some(b) => Totals { bytes: b, files: 1, ..Default::default() },
            None => Totals { errors: 1, ..Default::default() },
        },
    }
}

/// Walk a tree and also return every directory that meets `opts`. The root is always recorded.
pub fn walk_recording(root: &Path, opts: &WalkOpts) -> (Totals, Vec<DirRecord>) {
    let (t, mut recs) = walk(root, 0, Some(opts));
    let rk = crate::paths::key(root);
    if !recs.iter().any(|r| crate::paths::key(&r.path) == rk) {
        recs.push(DirRecord { path: root.to_path_buf(), bytes: t.bytes, recent: t.recent });
    }
    (t, recs)
}

fn walk(path: &Path, depth: usize, opts: Option<&WalkOpts>) -> (Totals, Vec<DirRecord>) {
    let mut t = Totals::default();
    let mut subdirs = Vec::new();
    match fs::read_dir(path) {
        Err(_) => {
            t.errors += 1;
            return (t, vec![]);
        }
        Ok(rd) => {
            for e in rd {
                let Ok(e) = e else {
                    t.errors += 1;
                    continue;
                };
                let Ok(ft) = e.file_type() else {
                    t.errors += 1;
                    continue;
                };
                if ft.is_symlink() {
                    continue; // symlinks and junctions: counted where they point, if at all
                }
                if ft.is_dir() {
                    subdirs.push(e.path());
                    continue;
                }
                match e.metadata() {
                    Ok(md) => {
                        let modified = md.modified().ok();
                        if counts_on_disk(&md) {
                            t.bytes += md.len();
                            // "New" means created in the window. Using the creation time keeps big files
                            // that are only modified in place (VM disks, databases) from counting whole.
                            let born = md.created().ok().or(modified);
                            if let (Some(cut), Some(m)) = (opts.and_then(|o| o.recent_after), born) {
                                if m >= cut {
                                    t.recent += md.len();
                                }
                            }
                        }
                        t.files += 1;
                        t.newest = max_time(t.newest, modified);
                    }
                    Err(_) => t.errors += 1,
                }
            }
        }
    }
    let (sub, mut recs) = subdirs
        .par_iter()
        .map(|d| walk(d, depth + 1, opts))
        .reduce(
            || (Totals::default(), Vec::new()),
            |(mut a, mut ra), (b, rb)| {
                a.add(&b);
                ra.extend(rb);
                (a, ra)
            },
        );
    t.add(&sub);
    if let Some(o) = opts {
        if depth <= o.record_depth && t.bytes >= o.record_min {
            recs.push(DirRecord { path: path.to_path_buf(), bytes: t.bytes, recent: t.recent });
        }
    }
    (t, recs)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sizes_add_up_and_records_respect_limits() {
        let d = tempfile::tempdir().unwrap();
        let a = d.path().join("a");
        let b = a.join("b");
        fs::create_dir_all(&b).unwrap();
        fs::write(d.path().join("top.bin"), vec![0u8; 100]).unwrap();
        fs::write(a.join("x.bin"), vec![0u8; 1000]).unwrap();
        fs::write(b.join("y.bin"), vec![0u8; 5000]).unwrap();

        let t = measure(d.path());
        assert_eq!(t.bytes, 6100);
        assert_eq!(t.files, 3);

        let (t2, recs) = walk_recording(d.path(), &WalkOpts { record_min: 2000, record_depth: 1, recent_after: None });
        assert_eq!(t2.bytes, 6100);
        let keys: Vec<_> = recs.iter().map(|r| (r.path.clone(), r.bytes)).collect();
        assert!(keys.contains(&(d.path().to_path_buf(), 6100)));
        assert!(keys.contains(&(a.clone(), 6000)));
        assert!(!keys.iter().any(|(p, _)| *p == b), "b is deeper than record_depth");
    }

    #[cfg(windows)]
    #[test]
    fn recent_counts_new_files_not_old_files_modified_in_place() {
        use std::os::windows::fs::FileTimesExt;
        use std::time::Duration;
        let d = tempfile::tempdir().unwrap();
        fs::write(d.path().join("new.bin"), vec![0u8; 700]).unwrap();
        let old = d.path().join("vm.vhdx");
        fs::write(&old, vec![0u8; 5000]).unwrap();
        let long_ago = SystemTime::now() - Duration::from_secs(90 * 86400);
        let times = fs::FileTimes::new().set_created(long_ago).set_modified(SystemTime::now());
        fs::File::options().write(true).open(&old).unwrap().set_times(times).unwrap();
        let cut = SystemTime::now() - Duration::from_secs(7 * 86400);
        let (t, _) = walk_recording(d.path(), &WalkOpts { record_min: 0, record_depth: 0, recent_after: Some(cut) });
        assert_eq!(t.bytes, 5700);
        assert_eq!(t.recent, 700, "the old disk image modified today is not new data");
    }
}