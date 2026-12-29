//! Find rebuildable folders (node_modules, venvs, Rust target, ...) inside projects
//! that have not been touched for a while.

use crate::rules::{Found, Item, PROJECTS};
use crate::size;
use rayon::prelude::*;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::SystemTime;

pub struct Artifact {
    pub kind: &'static str,
    pub project: PathBuf,
    pub path: PathBuf,
}

/// Names never descended into while searching. Besides system folders, this covers build
/// outputs, whose nested node_modules belong to the build tool, not to a project.
const SKIP: &[&str] = &[
    "$recycle.bin",
    "system volume information",
    "appdata",
    "windows",
    "program files",
    "program files (x86)",
    "programdata",
    "target",
    "build",
    "dist",
    "out",
    "bin",
    "obj",
    "site-packages",
    "vendor",
    // Installed programs and games, which can sit anywhere on a second drive.
    "programs",
    "resources",
    "windows.old",
    "windowsapps",
    "steamlibrary",
    "steamapps",
    "xboxgames",
];

/// Hidden folders (`.vscode`, `.cursor`, `.git`, `.cache`, ...) hold installed tools and
/// extensions whose node_modules must not be touched, so the search never enters them.
fn skip_dir(name_lower: &str) -> bool {
    name_lower.starts_with('.') || SKIP.contains(&name_lower)
}

/// Decide whether `dir` (named `name`, inside `parent`) is a known rebuildable folder.
pub fn classify(name: &str, dir: &Path, parent: &Path) -> Option<&'static str> {
    let has = |p: PathBuf| p.exists();
    match name {
        "node_modules" if has(parent.join("package.json")) => Some("node_modules"),
        ".venv" | "venv" | "env" | ".env" if has(dir.join("pyvenv.cfg")) => Some("python venv"),
        "target" if has(parent.join("Cargo.toml")) && has(dir.join("CACHEDIR.TAG")) => Some("rust target"),
        ".next" if has(parent.join("package.json")) => Some("next.js build"),
        ".tox" if has(parent.join("tox.ini")) || has(parent.join("pyproject.toml")) => Some("tox envs"),
        _ => None,
    }
}

pub fn find(roots: &[PathBuf], max_depth: usize) -> Vec<Artifact> {
    roots.par_iter().flat_map(|r| search(r, 0, max_depth)).collect()
}

fn search(dir: &Path, depth: usize, max_depth: usize) -> Vec<Artifact> {
    let Ok(rd) = fs::read_dir(dir) else { return vec![] };
    let mut found = vec![];
    let mut descend = vec![];
    for e in rd.flatten() {
        let Ok(ft) = e.file_type() else { continue };
        if !ft.is_dir() || ft.is_symlink() {
            continue;
        }
        let name = e.file_name().to_string_lossy().to_string();
        let path = e.path();
        if let Some(kind) = classify(&name, &path, dir) {
            found.push(Artifact { kind, project: dir.to_path_buf(), path });
        } else if depth < max_depth && !skip_dir(&name.to_lowercase()) {
            descend.push(path);
        }
    }
    let deeper: Vec<Artifact> = descend.par_iter().flat_map(|d| search(d, depth + 1, max_depth)).collect();
    found.extend(deeper);
    found
}

/// Newest modification time among a project's own files, ignoring build folders and .git.
/// Bounded so a huge project does not stall the scan.
pub fn last_touched(project: &Path) -> Option<SystemTime> {
    let mut newest = None;
    let mut budget = 20_000usize;
    let mut stack = vec![(project.to_path_buf(), 0usize)];
    while let Some((d, depth)) = stack.pop() {
        let Ok(rd) = fs::read_dir(&d) else { continue };
        for e in rd.flatten() {
            if budget == 0 {
                return newest;
            }
            budget -= 1;
            let Ok(ft) = e.file_type() else { continue };
            if ft.is_symlink() {
                continue;
            }
            let name = e.file_name().to_string_lossy().to_lowercase();
            if ft.is_dir() {
                if depth < 6 && name != ".git" && classify(&name, &e.path(), &d).is_none() {
                    stack.push((e.path(), depth + 1));
                }
            } else if let Ok(md) = e.metadata() {
                newest = size::max_time(newest, md.modified().ok());
            }
        }
    }
    newest
}

/// Build-folder items for projects untouched for at least `min_age_days`.
pub fn discover(roots: &[PathBuf], min_age_days: f64) -> Option<Found> {
    if roots.is_empty() {
        return None;
    }
    let arts = find(roots, 8);
    let mut items: Vec<Item> = arts
        .par_iter()
        .filter_map(|a| {
            let own = fs::metadata(&a.project).and_then(|m| m.modified()).ok();
            let touched = size::max_time(last_touched(&a.project), own);
            let age = touched.map(crate::fmt::days_since).unwrap_or(f64::INFINITY);
            if age < min_age_days {
                return None;
            }
            let t = size::measure(&a.path);
            let name = a.project.file_name().unwrap_or_default().to_string_lossy();
            Some(Item {
                label: format!("{name}  {}  (project untouched {})", a.kind, crate::fmt::span(age)),
                root: a.project.clone(),
                paths: vec![a.path.clone()],
                bytes: t.bytes,
                files: t.files,
                newest: touched,
                cleanable: true,
                note: None,
                suggested: true,
            })
        })
        .filter(|i| i.bytes > 0)
        .collect();
    items.sort_by_key(|i| std::cmp::Reverse(i.bytes));
    Some(Found { rule: &PROJECTS, roots: roots.to_vec(), items })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finds_only_real_artifacts() {
        let d = tempfile::tempdir().unwrap();
        let web = d.path().join("web");
        fs::create_dir_all(web.join("node_modules/lodash")).unwrap();
        fs::write(web.join("package.json"), "{}").unwrap();
        fs::write(web.join("node_modules/lodash/index.js"), vec![b'x'; 300]).unwrap();
        // A folder that is merely named node_modules, with no package.json beside it: not touched.
        fs::create_dir_all(d.path().join("notes/node_modules")).unwrap();
        // A Rust project and a venv.
        let rs = d.path().join("deep/a/rusty");
        fs::create_dir_all(rs.join("target/debug")).unwrap();
        fs::write(rs.join("Cargo.toml"), "").unwrap();
        fs::write(rs.join("target/CACHEDIR.TAG"), "").unwrap();
        let py = d.path().join("py");
        fs::create_dir_all(py.join(".venv/Lib")).unwrap();
        fs::write(py.join(".venv/pyvenv.cfg"), "home = x").unwrap();
        // A folder called target that is not Cargo's.
        fs::create_dir_all(d.path().join("design/target")).unwrap();
        // Installed editor extensions look like projects but must never be touched.
        let ext = d.path().join(".vscode/extensions/some.ext-1.0");
        fs::create_dir_all(ext.join("node_modules/dep")).unwrap();
        fs::write(ext.join("package.json"), "{}").unwrap();
        fs::write(ext.join("node_modules/dep/i.js"), "x").unwrap();
        // node_modules that a build tool wrote inside its output folder.
        let webjar = d.path().join("play/target/webjars/npm");
        fs::create_dir_all(webjar.join("node_modules")).unwrap();
        fs::write(webjar.join("package.json"), "{}").unwrap();

        let mut kinds: Vec<_> = find(&[d.path().to_path_buf()], 8).into_iter().map(|a| a.kind).collect();
        kinds.sort();
        assert_eq!(kinds, vec!["node_modules", "python venv", "rust target"]);

        // Fresh projects are filtered out by age; age 0 keeps those with content.
        assert!(discover(&[d.path().to_path_buf()], 30.0).unwrap().items.is_empty());
        let all = discover(&[d.path().to_path_buf()], 0.0).unwrap();
        assert!(all.items.iter().any(|i| i.label.contains("node_modules") && i.bytes == 300));
    }
}
