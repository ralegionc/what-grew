//! Path helpers: env expansion, simple globbing, comparison keys and safety guards.

use std::env;
use std::fs;
use std::path::{Component, Path, PathBuf};

pub fn home() -> Option<PathBuf> {
    env::var_os("USERPROFILE")
        .or_else(|| env::var_os("HOME"))
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
}

/// Where snapshots, config and the quarantine index live.
/// `WHATGREW_HOME` overrides the default (`%LOCALAPPDATA%\whatgrew` on Windows).
pub fn data_dir() -> PathBuf {
    if let Some(p) = env::var_os("WHATGREW_HOME").filter(|v| !v.is_empty()) {
        return PathBuf::from(p);
    }
    if let Some(p) = env::var_os("LOCALAPPDATA").filter(|v| !v.is_empty()) {
        return PathBuf::from(p).join("whatgrew");
    }
    if let Some(p) = env::var_os("XDG_DATA_HOME").filter(|v| !v.is_empty()) {
        return PathBuf::from(p).join("whatgrew");
    }
    home()
        .unwrap_or_else(|| PathBuf::from("."))
        .join(".local")
        .join("share")
        .join("whatgrew")
}

/// Expand `%VAR%` anywhere and `~` at the start. Returns None if a variable is unset,
/// so a rule never falls back to a half-expanded path.
pub fn expand(template: &str) -> Option<PathBuf> {
    let mut s = String::new();
    let mut rest = template;
    if let Some(r) = rest.strip_prefix('~') {
        s.push_str(home()?.to_str()?);
        rest = r;
    }
    while let Some(start) = rest.find('%') {
        s.push_str(&rest[..start]);
        let after = &rest[start + 1..];
        let end = after.find('%')?;
        let val = env::var(&after[..end]).ok().filter(|v| !v.is_empty())?;
        s.push_str(&val);
        rest = &after[end + 1..];
    }
    s.push_str(rest);
    if cfg!(windows) {
        s = s.replace('/', "\\");
    }
    Some(PathBuf::from(s))
}

/// Match a name against a pattern with at most one `*`. Case-insensitive on Windows.
pub fn wild_match(pattern: &str, name: &str) -> bool {
    let (p, n) = if cfg!(windows) {
        (pattern.to_lowercase(), name.to_lowercase())
    } else {
        (pattern.to_string(), name.to_string())
    };
    match p.split_once('*') {
        None => p == n,
        Some((pre, post)) => n.len() >= pre.len() + post.len() && n.starts_with(pre) && n.ends_with(post),
    }
}

/// Expand a template, then resolve any path component containing `*` against the disk.
/// A leading `*:` means "every drive letter that exists" (Windows only).
pub fn expand_glob(template: &str) -> Vec<PathBuf> {
    if let Some(rest) = template.strip_prefix("*:") {
        if !cfg!(windows) {
            return vec![];
        }
        return ('A'..='Z')
            .filter(|l| Path::new(&format!("{l}:\\")).exists())
            .flat_map(|l| expand_glob(&format!("{l}:{rest}")))
            .collect();
    }
    let Some(p) = expand(template) else { return vec![] };
    let mut current: Vec<PathBuf> = vec![PathBuf::new()];
    for comp in p.components() {
        let part = comp.as_os_str().to_string_lossy().to_string();
        if part.contains('*') {
            let mut next = vec![];
            for base in &current {
                if let Ok(rd) = fs::read_dir(base) {
                    for e in rd.flatten() {
                        if wild_match(&part, &e.file_name().to_string_lossy()) {
                            next.push(e.path());
                        }
                    }
                }
            }
            current = next;
        } else {
            for base in current.iter_mut() {
                base.push(comp.as_os_str());
            }
        }
    }
    current
}

/// Normalised string for comparing paths (case-folded on Windows, no trailing separator).
pub fn key(p: &Path) -> String {
    let s = p.to_string_lossy();
    let t = s.trim_end_matches(['\\', '/']);
    let t = if t.is_empty() { s.as_ref() } else { t };
    if cfg!(windows) {
        t.replace('/', "\\").to_lowercase()
    } else {
        t.to_string()
    }
}

pub fn key_str(s: &str) -> String {
    key(Path::new(s))
}

/// Parent key of a key string, or None at the top.
pub fn parent_key(k: &str) -> Option<String> {
    Path::new(k).parent().map(key).filter(|p| !p.is_empty() && p != k)
}

/// True if `child` is strictly inside `parent`.
pub fn is_within(child: &Path, parent: &Path) -> bool {
    let c = key(child);
    let p = key(parent);
    c.len() > p.len() && c.starts_with(&p) && matches!(c.as_bytes()[p.len()], b'\\' | b'/')
}

pub fn is_within_or_eq(child: &Path, parent: &Path) -> bool {
    key(child) == key(parent) || is_within(child, parent)
}

/// Drive or share prefix used to decide whether a rename can stay on one volume.
pub fn volume(p: &Path) -> String {
    match p.components().next() {
        Some(Component::Prefix(px)) => px.as_os_str().to_string_lossy().to_lowercase(),
        _ => "/".into(),
    }
}

/// Paths the tool must never move or delete, whatever a rule says.
pub fn is_protected(p: &Path) -> bool {
    let normal = p.components().filter(|c| matches!(c, Component::Normal(_))).count();
    if normal < 2 {
        return true; // C:\, C:\Users, /home
    }
    if p.components().any(|c| matches!(c, Component::ParentDir)) {
        return true;
    }
    let k = key(p);
    let vars = [
        "USERPROFILE",
        "HOME",
        "SystemRoot",
        "windir",
        "ProgramFiles",
        "ProgramFiles(x86)",
        "ProgramData",
        "APPDATA",
        "LOCALAPPDATA",
        "OneDrive",
        "TEMP",
        "TMP",
    ];
    vars.iter()
        .filter_map(env::var_os)
        .filter(|v| !v.is_empty())
        .any(|v| key(Path::new(&v)) == k)
}

/// File size that also works for locked system files (hiberfil.sys, pagefile.sys),
/// by reading the directory listing when opening the file is refused.
pub fn file_size(p: &Path) -> Option<u64> {
    if let Ok(md) = fs::metadata(p) {
        return if md.is_file() { Some(md.len()) } else { None };
    }
    let parent = p.parent()?;
    let name = p.file_name()?.to_string_lossy().to_lowercase();
    for e in fs::read_dir(parent).ok()?.flatten() {
        if e.file_name().to_string_lossy().to_lowercase() == name {
            return e.metadata().ok().filter(|m| m.is_file()).map(|m| m.len());
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wildcard() {
        assert!(wild_match("*", "anything"));
        assert!(wild_match("Canonical*", "CanonicalGroupLimited.Ubuntu"));
        assert!(wild_match("*.vhdx", "ext4.vhdx"));
        assert!(!wild_match("*.vhdx", "ext4.vhd"));
        assert!(!wild_match("ab*ba", "aba"));
    }

    #[test]
    fn within() {
        let a = Path::new("/x/cache");
        assert!(is_within(Path::new("/x/cache/pip"), a));
        assert!(!is_within(Path::new("/x/cachey"), a));
        assert!(!is_within(a, a));
        assert!(is_within_or_eq(a, a));
    }

    #[test]
    fn shallow_paths_are_protected() {
        assert!(is_protected(Path::new("/")));
        assert!(is_protected(Path::new("/home")));
        assert!(is_protected(Path::new("/a/../b/c")));
        assert!(!is_protected(Path::new("/some/deep/cache")));
    }

    #[test]
    fn unset_variable_does_not_expand() {
        assert!(expand("%WHATGREW_SURELY_UNSET_VAR%/x").is_none());
    }
}
