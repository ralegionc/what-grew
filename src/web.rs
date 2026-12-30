//! The browser app: a tiny HTTP server on 127.0.0.1 that serves one page and a JSON API.
//!
//! Security: it listens on the loopback address only, every API call needs a random token
//! that only the page opened by whatgrew knows (sent as a custom header, so other web pages
//! cannot forge it without a CORS preflight that this server never approves), and the Host
//! header must be the loopback address (stops DNS rebinding). Cleaning only ever acts on
//! items found by the scan, looked up by key on the server.

use crate::config::Config;
use crate::rules::{self, Found, Item, Rule, Safety};
use crate::{activity, diff, fmt, paths, quarantine, snapshot};
use anyhow::Result;
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::HashSet;
use std::fs;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

const PAGE: &str = include_str!("web/index.html");
/// Quit when the page has been closed for this long.
const IDLE_EXIT: Duration = Duration::from_secs(120);

struct Shared {
    home: PathBuf,
    cfg: Config,
    token: String,
    port: u16,
    found: Vec<Found>,
    /// When the shown results were measured.
    scanned_at: Option<DateTime<Utc>>,
    /// Set while a scan runs: when it started, and which rules have reported so far.
    scanning: Option<(Instant, HashSet<&'static str>)>,
    snapping: Option<Instant>,
    message: Option<(String, bool)>,
    last_seen: Option<Instant>,
}

type State = Arc<Mutex<Shared>>;

// ---------- results cache, so the page has numbers the moment it opens ----------

#[derive(Serialize, Deserialize)]
struct CacheFile {
    scanned_at: DateTime<Utc>,
    groups: Vec<CacheGroup>,
}

#[derive(Serialize, Deserialize)]
struct CacheGroup {
    rule: String,
    roots: Vec<PathBuf>,
    items: Vec<CacheItem>,
}

#[derive(Serialize, Deserialize)]
struct CacheItem {
    label: String,
    root: PathBuf,
    paths: Vec<PathBuf>,
    bytes: u64,
    files: u64,
    newest: Option<u64>,
    cleanable: bool,
    note: Option<String>,
    suggested: bool,
}

fn cache_path(home: &Path) -> PathBuf {
    home.join("last_scan.json")
}

fn to_secs(t: Option<SystemTime>) -> Option<u64> {
    t.and_then(|t| t.duration_since(UNIX_EPOCH).ok()).map(|d| d.as_secs())
}

fn save_cache(home: &Path, found: &[Found], at: DateTime<Utc>) {
    let file = CacheFile {
        scanned_at: at,
        groups: found
            .iter()
            .map(|f| CacheGroup {
                rule: f.rule.id.into(),
                roots: f.roots.clone(),
                items: f
                    .items
                    .iter()
                    .map(|i| CacheItem {
                        label: i.label.clone(),
                        root: i.root.clone(),
                        paths: i.paths.clone(),
                        bytes: i.bytes,
                        files: i.files,
                        newest: to_secs(i.newest),
                        cleanable: i.cleanable,
                        note: i.note.clone(),
                        suggested: i.suggested,
                    })
                    .collect(),
            })
            .collect(),
    };
    if let Ok(b) = serde_json::to_vec(&file) {
        let _ = fs::create_dir_all(home);
        let _ = fs::write(cache_path(home), b);
    }
}

fn load_cache(home: &Path) -> Option<(Vec<Found>, DateTime<Utc>)> {
    let file: CacheFile = serde_json::from_slice(&fs::read(cache_path(home)).ok()?).ok()?;
    let found = file
        .groups
        .into_iter()
        .filter_map(|g| {
            let rule = rules::find_rule(&g.rule)?;
            let items = g
                .items
                .into_iter()
                .map(|i| Item {
                    label: i.label,
                    root: i.root,
                    paths: i.paths,
                    bytes: i.bytes,
                    files: i.files,
                    newest: i.newest.map(|s| UNIX_EPOCH + Duration::from_secs(s)),
                    cleanable: i.cleanable,
                    note: i.note,
                    suggested: i.suggested,
                })
                .collect();
            Some(Found { rule, roots: g.roots, items })
        })
        .collect();
    Some((found, file.scanned_at))
}

// ---------- background work ----------

fn start_scan(state: &State, then_snapshot: bool) {
    let cfg = {
        let mut s = state.lock().unwrap();
        if s.scanning.is_some() {
            return;
        }
        s.scanning = Some((Instant::now(), HashSet::new()));
        s.cfg.clone()
    };
    let st = state.clone();
    std::thread::spawn(move || {
        crate::discover_each(&cfg, true, |f| {
            // Replace this category as soon as it is measured, so the page fills in live.
            let mut s = st.lock().unwrap();
            if let Some((_, seen)) = s.scanning.as_mut() {
                seen.insert(f.rule.id);
            }
            match s.found.iter().position(|x| x.rule.id == f.rule.id) {
                Some(i) => s.found[i] = f,
                None => s.found.push(f),
            }
            s.found.sort_by_key(|f| std::cmp::Reverse(f.bytes()));
        });
        {
            let mut s = st.lock().unwrap();
            // Categories that did not report this time have nothing left.
            if let Some((_, seen)) = s.scanning.take() {
                s.found.retain(|f| seen.contains(f.rule.id));
            }
            let now = Utc::now();
            s.scanned_at = Some(now);
            save_cache(&s.home, &s.found, now);
        }
        if then_snapshot {
            start_snapshot(&st);
        }
    });
}

fn start_snapshot(state: &State) {
    let (home, cfg) = {
        let mut s = state.lock().unwrap();
        if s.snapping.is_some() {
            return;
        }
        s.snapping = Some(Instant::now());
        (s.home.clone(), s.cfg.clone())
    };
    let st = state.clone();
    std::thread::spawn(move || {
        let r = crate::take_snapshot(&home, &cfg, &cfg.roots);
        let mut s = st.lock().unwrap();
        s.snapping = None;
        if let Err(e) = r {
            s.message = Some((format!("Could not measure your folders: {e}"), true));
        }
    });
}

/// A snapshot is due when there is none, or the newest is more than 20 hours old.
fn snapshot_due(home: &Path) -> bool {
    match snapshot::list_in(&snapshot::dir_in(home)).last() {
        None => true,
        Some(s) => Utc::now() - s.taken_at > chrono::Duration::hours(20),
    }
}

// ---------- plain-language descriptions ----------

struct Plain {
    title: &'static str,
    icon: &'static str,
    what: &'static str,
}

/// Names and explanations for people who do not know what a "cache" is.
fn plain(rule: &Rule) -> Plain {
    let p = |title, icon, what| Plain { title, icon, what };
    match rule.id {
        "browsers" => p("Website leftovers in your browsers", "🌐", "Copies of pictures and pages from sites you visited, kept so they open faster. Passwords, history and bookmarks are not touched. Close your browser first for the best result."),
        "chat-apps" => p("Discord, Slack and Teams leftovers", "💬", "Pictures and videos these apps saved while you chatted. Your messages are safe on their servers."),
        "temp" => p("Old temporary files", "🗑️", "Files programs left behind more than 3 days ago. Windows and apps make new ones when they need them."),
        "crashdumps" => p("Crash reports", "💥", "Memory dumps saved when an app crashed. Only useful to the app's developers."),
        "error-reports" => p("Windows problem reports", "📋", "Reports Windows collected about app crashes. Already sent, or never going to be."),
        "installers" => p("Old installers in Downloads", "📦", "Setup files you downloaded over a month ago. The programs are usually already installed. Keep any you could not download again."),
        "copies" => p("Repeat downloads", "👯", "Files you downloaded twice, like setup (1).exe next to setup.exe with exactly the same contents. The first copy stays."),
        "bigfiles" => p("Big files you may have forgotten", "🎞️", "Your own files over 1 GB that have not changed in a year: videos, disk images, archives. whatgrew never removes your files. Click Show to look at one and decide."),
        "recyclebin" => p("Recycle Bin", "♻️", "Files you deleted still use space until the Recycle Bin is emptied. Right-click the Recycle Bin on your desktop and choose Empty Recycle Bin."),
        "hiberfil" => p("Hibernation file", "😴", "Windows reserves this space so your PC can hibernate. Advanced users can shrink it with a command."),
        "winupdate" => p("Windows Update downloads", "🪟", "Update files Windows keeps. Use Settings > System > Storage > Temporary files to clear them."),
        "shaders" => p("Graphics card caches", "🎮", "Prepared graphics for games. Games rebuild them; the first start afterwards may stutter a little."),
        "vscode" => p("VS Code leftovers", "🧩", "Caches of the code editor. Close VS Code first."),
        "jetbrains" => p("JetBrains editor caches", "🧩", "Search indexes for PyCharm, IntelliJ and friends. Old versions you no longer use are dead weight."),
        "hf" => p("Downloaded AI models (Hugging Face)", "🤖", "AI models downloaded by Python programs. Each one downloads again the next time a program needs it, which can take a while."),
        "hf-datasets" | "hf-xet" => p("Hugging Face download leftovers", "🤖", "Helper files from downloading AI models and data. Recreated when needed."),
        "torch" => p("Downloaded AI models (PyTorch)", "🤖", "Model files downloaded by PyTorch programs. They download again when needed."),
        "ollama" => p("Ollama AI models", "🤖", "Models for the Ollama app. Remove them inside Ollama with: ollama rm <name>."),
        "ollama-updates" => p("Ollama update downloads", "🤖", "An update Ollama downloaded in the background. It downloads again if still needed."),
        "lmstudio" => p("LM Studio AI models", "🤖", "Models you downloaded in LM Studio. Remove ones you no longer chat with."),
        "docker" => p("Docker virtual disk", "🐳", "Docker keeps everything in one big file that never shrinks by itself. Cleaning it takes a few commands (shown below)."),
        "wsl" => p("Linux (WSL) virtual disks", "🐧", "Each Linux installed through WSL lives in one big file that does not shrink by itself."),
        "projects" => p("Old coding projects", "🗂️", "Downloaded packages inside programming projects you have not opened for a month. Your code is not touched; the packages reinstall with one command."),
        "pip" => p("Python package downloads (pip)", "🐍", "Installer files kept by pip. Your installed Python packages keep working."),
        "uv" => p("Python package downloads (uv)", "🐍", "Installer files kept by uv. Your Python environments keep working."),
        "conda" => p("Python package downloads (conda)", "🐍", "Conda's package store. Environments can share files with it, so clean it with the command below."),
        "npm" => p("JavaScript package downloads (npm)", "📜", "Package files kept by npm. Projects keep working; new installs download them again."),
        "yarn" | "pnpm" | "bun" | "deno" => p(rule.name, "📜", "Package files kept by a JavaScript tool. Projects keep working; new installs download them again."),
        _ => p(rule.name, "🧰", rule.about),
    }
}

fn safety_text(s: Safety) -> &'static str {
    match s {
        Safety::Safe => "Safe to remove",
        Safety::Redownload => "Comes back when needed, may need a download",
        Safety::Manual => "For your information only",
    }
}

/// `C:\Users\me\AppData\Local\BraveSoftware\...\Profile 1\Cache` becomes a short, readable name.
pub(crate) fn friendly_path(p: &str) -> String {
    let path = Path::new(p);
    let rel = paths::home().and_then(|h| path.strip_prefix(&h).ok().map(Path::to_path_buf));
    // Folder names that are just IDs (hashes, GUIDs) mean nothing to people; drop them.
    let is_id = |s: &str| {
        let t: String = s.chars().filter(|c| !matches!(c, '-' | '{' | '}' | '_')).collect();
        t.len() >= 12 && t.chars().all(|c| c.is_ascii_hexdigit())
    };
    let parts: Vec<String> = match &rel {
        Some(r) => r.components().map(|c| c.as_os_str().to_string_lossy().to_string()).collect(),
        None => path.components().map(|c| c.as_os_str().to_string_lossy().to_string()).collect(),
    };
    let parts: Vec<String> = parts.into_iter().filter(|s| !is_id(s) && s != "\\" && s != "/").collect();
    let low: Vec<String> = parts.iter().map(|s| s.to_lowercase()).collect();
    if low.len() >= 3 && low[0] == "appdata" {
        let app = &parts[2];
        let tail = parts.last().unwrap();
        return if parts.len() > 3 { format!("{app} › {tail}") } else { format!("{app} (app data)") };
    }
    match parts.len() {
        0 => p.to_string(),
        1 if parts[0].ends_with(':') => format!("Drive {}", parts[0]),
        1 => parts[0].clone(),
        n => format!("{} › {}", parts[n - 2], parts[n - 1]),
    }
}

fn item_title(rule: &Rule, it: &Item) -> String {
    if rule.id == "browsers" {
        let s = it.root.to_string_lossy().to_lowercase();
        let browser = if s.contains("brave") {
            "Brave"
        } else if s.contains("edge") {
            "Edge"
        } else if s.contains("chrome") {
            "Chrome"
        } else {
            "Firefox"
        };
        let profile = it.root.parent().and_then(|p| p.file_name()).map(|n| n.to_string_lossy().to_string()).unwrap_or_default();
        let kind = if s.ends_with("code cache") { "script cache" } else { "page cache" };
        return format!("{browser} · {profile} · {kind}");
    }
    if let rules::Kind::OlderThan(days) = rule.kind {
        return format!("{} old files and folders (untouched for {days}+ days)", it.paths.len());
    }
    if matches!(rule.kind, rules::Kind::Contents) {
        return friendly_path(&it.label);
    }
    it.label.clone()
}

/// Stable across rescans: depends on where the item is, never on its label or size
/// (the temp-files label counts entries and changes every scan).
fn item_key(rule: &Rule, it: &Item) -> String {
    let what = match it.paths.as_slice() {
        [one] => one.to_string_lossy().to_string(),
        _ => "*".into(),
    };
    format!("{}|{}|{}", rule.id, it.root.display(), what)
}

fn when(t: DateTime<Utc>) -> String {
    t.with_timezone(&chrono::Local).format("%a %d %b, %H:%M").to_string()
}

fn ago_text(t: DateTime<Utc>) -> String {
    let d = (Utc::now() - t).num_seconds().max(0) as f64 / 86400.0;
    if d < 1.0 / 1440.0 {
        "just now".into()
    } else if d < 1.0 / 24.0 {
        format!("{} min ago", (d * 1440.0).round() as u64)
    } else {
        format!("{} ago", fmt::span(d))
    }
}

// ---------- the state the page shows ----------

fn disks() -> Vec<Value> {
    #[cfg(windows)]
    {
        use windows_sys::Win32::Storage::FileSystem::{GetDiskFreeSpaceExW, GetDriveTypeW, GetLogicalDrives};
        const DRIVE_FIXED: u32 = 3;
        let mask = unsafe { GetLogicalDrives() };
        let mut v = vec![];
        for i in 0..26u32 {
            if mask & (1 << i) == 0 {
                continue;
            }
            let letter = (b'A' + i as u8) as char;
            let root: Vec<u16> = format!("{letter}:\\").encode_utf16().chain(Some(0)).collect();
            if unsafe { GetDriveTypeW(root.as_ptr()) } != DRIVE_FIXED {
                continue;
            }
            let (mut free, mut total, mut _all) = (0u64, 0u64, 0u64);
            if unsafe { GetDiskFreeSpaceExW(root.as_ptr(), &mut free, &mut total, &mut _all) } != 0 && total > 0 {
                v.push(json!({"drive": format!("{letter}:"), "free": free, "total": total}));
            }
        }
        v
    }
    #[cfg(not(windows))]
    {
        vec![]
    }
}

/// "C:" for `C:\Users\me`; empty where there are no drive letters.
fn drive_of(p: &Path) -> String {
    let v = paths::volume(p);
    if v.ends_with(':') {
        v.trim_start_matches(r"\\?\").to_uppercase()
    } else {
        String::new()
    }
}

fn on_drive(p: &Path, drive: &str) -> bool {
    drive.is_empty() || drive_of(p) == drive
}

/// What grew, once per view: "" for all drives, then one entry per measured drive. Reading
/// snapshots is slow and the page polls, so the result is kept until a new snapshot appears.
fn grew_views(home: &Path) -> Value {
    static LAST: Mutex<Option<(PathBuf, Value)>> = Mutex::new(None);
    let list = snapshot::list_in(&snapshot::dir_in(home));
    let Some(newest) = list.last() else { return json!({}) };
    if let Some((p, v)) = LAST.lock().unwrap().as_ref() {
        if *p == newest.path {
            return v.clone();
        }
    }
    let Ok(new) = snapshot::Snapshot::load(&newest.path) else { return json!({}) };
    let mut views = serde_json::Map::new();
    views.insert(String::new(), grew_json(&list, newest, &new, ""));
    for r in &new.roots {
        let d = drive_of(Path::new(&r.path));
        if !d.is_empty() && !views.contains_key(&d) {
            let v = grew_json(&list, newest, &new, &d);
            views.insert(d, v);
        }
    }
    let v = Value::Object(views);
    *LAST.lock().unwrap() = Some((newest.path.clone(), v.clone()));
    v
}

/// The snapshot to compare with: about a week older, at least 12 hours older, and one that
/// already measured this drive (a drive added yesterday has no week-old numbers).
fn base_for(list: &[snapshot::SnapInfo], newest: &snapshot::SnapInfo, drive: &str) -> Option<snapshot::Snapshot> {
    let first = snapshot::pick_base(list, newest, chrono::Duration::days(7))?;
    list.iter()
        .filter(|s| s.taken_at >= first.taken_at && newest.taken_at - s.taken_at >= chrono::Duration::hours(12))
        .filter_map(|s| snapshot::Snapshot::load(&s.path).ok())
        .find(|s| s.roots.iter().any(|r| on_drive(Path::new(&r.path), drive)))
}

fn grew_json(list: &[snapshot::SnapInfo], newest: &snapshot::SnapInfo, new: &snapshot::Snapshot, drive: &str) -> Value {
    let min = 100 * 1024 * 1024;
    let mut new = new.clone();
    new.roots.retain(|r| on_drive(Path::new(&r.path), drive));
    let mut d = match base_for(list, newest, drive) {
        Some(old) => diff::diff(&old, &new, min),
        None if new.recent_days > 0 => diff::recent(&new, min),
        None => return Value::Null,
    };
    if d.roots.is_empty() && new.recent_days > 0 {
        d = diff::recent(&new, min); // the measured folders were changed in between
    }
    // Drives measured now that the older snapshot does not have, so the page can say so.
    let mut waiting: Vec<String> = new
        .roots
        .iter()
        .map(|r| drive_of(Path::new(&r.path)))
        .filter(|n| !d.roots.iter().any(|r| drive_of(Path::new(&r.path)) == *n))
        .collect();
    waiting.dedup();
    let rule_roots = rules::all_roots();
    let total: i64 = d.roots.iter().map(|r| r.delta).sum();
    let changes: Vec<Value> = d
        .changes
        .iter()
        .take(12)
        .map(|c| {
            let rule = rules::rule_for(Path::new(&c.path), &rule_roots);
            json!({
                "name": friendly_path(&c.path),
                "path": c.path,
                "delta": c.delta,
                "kind": c.kind,
                "cause": rule.map(|r| plain(r).title),
            })
        })
        .collect();
    json!({
        "mode": if d.recent { "new-files" } else { "compare" },
        "from": when(d.from),
        "to": when(d.to),
        "days": ((d.to - d.from).num_hours() as f64 / 24.0).round(),
        "total": total,
        "looks_in": d.roots.iter().map(|r| r.path.clone()).collect::<Vec<_>>(),
        "waiting": waiting,
        "changes": changes,
    })
}

/// Where an item lives. All paths of one item sit under its root, so they share a drive.
fn item_path(i: &Item) -> &Path {
    i.paths.first().unwrap_or(&i.root)
}

/// "Why is my disk full?" in one sentence: the biggest families of what we found, plus
/// what grew the most lately.
fn summary(found: &[Found], grew: &Value, drive: &str) -> String {
    let mut fam: Vec<(String, u64)> = vec![];
    for f in found {
        let bytes: u64 = f.items.iter().filter(|i| on_drive(item_path(i), drive)).map(|i| i.bytes).sum();
        let name = match f.rule.group {
            "AI models" => "AI models".to_string(),
            "Virtual disks" => "virtual disks (Docker, Linux)".to_string(),
            "Your files" => "big old files of yours".to_string(),
            "Python" | "JavaScript" | "Rust" | "Go" | ".NET" | "PHP" | "Java / Android" | "Projects" | "Editors" => "coding tools and packages".to_string(),
            _ => format!("the {}", plain(f.rule).title.to_lowercase()),
        };
        match fam.iter_mut().find(|(n, _)| *n == name) {
            Some(x) => x.1 += bytes,
            None => fam.push((name, bytes)),
        }
    }
    fam.sort_by_key(|(_, b)| std::cmp::Reverse(*b));
    fam.retain(|(_, b)| *b >= 200 * 1024 * 1024);
    let parts: Vec<String> = fam.iter().take(3).map(|(n, b)| format!("{n} ({})", fmt::bytes(*b))).collect();
    let mut out = match parts.len() {
        0 => return String::new(),
        1 => format!("Most of the space we can explain is {}.", parts[0]),
        2 => format!("Most of the space we can explain is {} and {}.", parts[0], parts[1]),
        _ => format!("Most of the space we can explain is {}, {} and {}.", parts[0], parts[1], parts[2]),
    };
    let top = grew["changes"].as_array().and_then(|a| a.iter().filter(|c| c["delta"].as_i64().unwrap_or(0) > 0).max_by_key(|c| c["delta"].as_i64()));
    if let Some(c) = top {
        let span = if grew["mode"] == "compare" { "Lately" } else { "This week" };
        out.push_str(&format!(" {span} the biggest newcomer is {} (+{}).", c["name"].as_str().unwrap_or("?"), fmt::bytes(c["delta"].as_i64().unwrap_or(0) as u64)));
    }
    out
}

fn state_json(s: &Shared) -> Value {
    let groups: Vec<Value> = s
        .found
        .iter()
        .map(|f| {
            let r = f.rule;
            let pl = plain(r);
            let items: Vec<Value> = f
                .items
                .iter()
                .map(|i| {
                    json!({
                        "key": item_key(r, i),
                        "title": item_title(r, i),
                        "path": i.paths.first().map(|p| p.to_string_lossy().to_string()),
                        "drive": drive_of(item_path(i)),
                        "bytes": i.bytes,
                        "used": fmt::ago(i.newest),
                        "age_days": i.newest.and_then(|t| t.elapsed().ok()).map(|d| d.as_secs() / 86400),
                        "suggested": i.suggested && i.cleanable,
                        "cleanable": i.cleanable && r.safety != Safety::Manual,
                        "note": i.note,
                    })
                })
                .collect();
            json!({
                "id": r.id,
                "title": pl.title,
                "icon": pl.icon,
                "what": pl.what,
                "safety": r.safety,
                "safety_text": safety_text(r.safety),
                "commands": if r.safety == Safety::Manual { r.commands.to_vec() } else { vec![] },
                "items": items,
            })
        })
        .collect();

    let keep = s.cfg.auto_empty_days;
    let undo: Vec<Value> = quarantine::list(&s.home)
        .iter()
        .map(|b| {
            let frees = (keep > 0).then(|| when(b.created + chrono::Duration::days(keep as i64)));
            let entries: Vec<Value> = b
                .entries
                .iter()
                .filter(|e| e.state == quarantine::State::Stored)
                .map(|e| {
                    let what = rules::find_rule(&e.rule).map(|r| plain(r).title).unwrap_or("Other");
                    json!({"name": friendly_path(&e.original.to_string_lossy()), "bytes": e.bytes, "what": what})
                })
                .collect();
            json!({"id": b.id, "when": ago_text(b.created), "bytes": b.stored_bytes(), "count": b.stored_count(), "frees_on": frees, "entries": entries})
        })
        .collect();
    let held: u64 = quarantine::list(&s.home).iter().map(|b| b.stored_bytes()).sum();
    let events = activity::read(&s.home);
    let activity: Vec<Value> = events
        .iter()
        .rev()
        .take(8)
        .map(|e| json!({"when": ago_text(e.at), "what": e.what, "bytes": e.bytes, "count": e.count}))
        .collect();
    let grew = grew_views(&s.home);
    let mut disks = disks();
    let mut summaries = serde_json::Map::new();
    summaries.insert(String::new(), summary(&s.found, &grew[""], "").into());
    for d in disks.iter_mut() {
        let letter = d["drive"].as_str().unwrap_or("").to_string();
        summaries.insert(letter.clone(), summary(&s.found, &grew[letter.as_str()], &letter).into());
        d["covered"] = covers(&s.cfg, &letter).into();
    }

    json!({
        "scanning": s.scanning.as_ref().map(|(t, seen)| json!({"secs": t.elapsed().as_secs(), "done": seen.len(), "of": rules::RULES.len() + 1})),
        "snapshotting": s.snapping.map(|t| t.elapsed().as_secs()),
        "checked": s.scanned_at.map(ago_text),
        "held": held,
        "auto_empty_days": keep,
        "groups": groups,
        "undo": undo,
        "summary": summaries,
        "view": s.cfg.view_drive,
        "grew": grew,
        "activity": activity,
        "freed_total": activity::freed(&events),
        "installed": crate::is_installed(),
        "can_install": cfg!(windows),
        "tour": !s.home.join("tour_seen").exists(),
        "disks": disks,
        "message": s.message.as_ref().map(|(m, err)| json!({"text": m, "error": err})),
    })
}

/// Are both a measured folder and a project folder configured on this drive?
fn covers(cfg: &Config, drive: &str) -> bool {
    [&cfg.roots, &cfg.project_roots].iter().all(|l| l.iter().any(|p| drive_of(p) == drive))
}

// ---------- actions ----------

#[derive(Deserialize)]
struct DriveReq {
    drive: String,
}

/// Remember which drive the page shows. Only real drives (or "" for all) are accepted.
fn do_view(state: &State, req: DriveReq) -> Value {
    if !req.drive.is_empty() && !disks().iter().any(|d| d["drive"] == req.drive.as_str()) {
        return json!({"ok": false, "text": "There is no such drive."});
    }
    let mut s = state.lock().unwrap();
    s.cfg.view_drive = req.drive;
    json!({"ok": s.cfg.save(&s.home).is_ok()})
}

/// Start measuring a drive that is not covered yet: its folders, and old projects on it.
fn do_add_drive(state: &State, req: DriveReq) -> Value {
    if !disks().iter().any(|d| d["drive"] == req.drive.as_str()) {
        return json!({"ok": false, "text": "There is no such drive."});
    }
    {
        let mut s = state.lock().unwrap();
        if s.scanning.is_some() || s.snapping.is_some() {
            return json!({"ok": false, "text": "Still checking your PC. Try again in a moment."});
        }
        // On the drive with your user folder, that folder is enough; elsewhere, the whole drive.
        let root = match paths::home() {
            Some(h) if drive_of(&h) == req.drive => h,
            _ => PathBuf::from(format!("{}\\", req.drive)),
        };
        let mut cfg = s.cfg.clone();
        for list in [&mut cfg.roots, &mut cfg.project_roots] {
            if !list.iter().any(|p| drive_of(p) == req.drive) {
                list.push(root.clone());
            }
        }
        if let Err(e) = cfg.save(&s.home) {
            return json!({"ok": false, "text": format!("Could not save that: {e}")});
        }
        s.cfg = cfg;
    }
    start_scan(state, true);
    json!({"ok": true})
}

#[derive(Deserialize)]
struct CleanReq {
    keys: Vec<String>,
    #[serde(default)]
    now: bool,
}

#[derive(Deserialize)]
struct IdReq {
    id: Option<String>,
}

#[derive(Deserialize)]
struct PathReq {
    path: String,
}

fn do_clean(state: &State, req: CleanReq) -> Value {
    let mut s = state.lock().unwrap();
    if s.scanning.is_some() {
        return json!({"ok": false, "text": "Still checking your PC. Try again in a moment."});
    }
    let want: HashSet<&str> = req.keys.iter().map(String::as_str).collect();
    let mut picked: Vec<(&'static str, Item)> = vec![];
    for f in &s.found {
        if f.rule.safety == Safety::Manual {
            continue;
        }
        for i in &f.items {
            if i.cleanable && want.contains(item_key(f.rule, i).as_str()) {
                picked.push((f.rule.id, i.clone()));
            }
        }
    }
    if picked.is_empty() {
        return json!({"ok": false, "text": "Nothing to clean: the list changed. Refresh and try again."});
    }
    let refs: Vec<(&str, &Item)> = picked.iter().map(|(r, i)| (*r, i)).collect();
    let home = s.home.clone();
    let res = if req.now { quarantine::delete_now(&refs) } else { quarantine::quarantine(&home, &refs) };
    if let (true, Ok(o)) = (req.now, &res) {
        activity::log(&home, "deleted", o.bytes, o.done);
    }
    let out = match res {
        Err(e) => return json!({"ok": false, "text": format!("Nothing was changed: {e}")}),
        Ok(o) => o,
    };
    let failed: HashSet<PathBuf> = out.failed.iter().map(|(p, _)| p.clone()).collect();
    let done_keys: HashSet<String> = picked
        .iter()
        .filter(|(_, i)| !i.paths.iter().any(|p| failed.contains(p)))
        .map(|(r, i)| item_key(rules::find_rule(r).unwrap(), i))
        .collect();
    for f in s.found.iter_mut() {
        let rule = f.rule;
        f.items.retain(|i| !done_keys.contains(&item_key(rule, i)));
    }
    s.found.retain(|f| !f.items.is_empty());
    let at = s.scanned_at.unwrap_or_else(Utc::now);
    save_cache(&home, &s.found, at);
    let skipped = if out.failed.is_empty() {
        String::new()
    } else {
        format!(" {} files were in use and were skipped; close those apps and try again.", out.failed.len())
    };
    let text = if req.now {
        format!("Done. {} freed.{skipped}", fmt::bytes(out.bytes))
    } else if s.cfg.auto_empty_days > 0 {
        format!(
            "Done. {} moved to the Undo box. It empties itself in {} days, or empty it now to get the space back.{skipped}",
            fmt::bytes(out.bytes),
            s.cfg.auto_empty_days
        )
    } else {
        format!("Done. {} moved to the Undo box. Empty it to get the space back.{skipped}", fmt::bytes(out.bytes))
    };
    s.message = Some((text.clone(), false));
    json!({"ok": true, "text": text, "bytes": out.bytes})
}

fn do_undo(state: &State, req: IdReq, restore: bool) -> Value {
    let home = state.lock().unwrap().home.clone();
    let ids: Vec<String> = match req.id {
        Some(id) => vec![id],
        None => quarantine::list(&home).into_iter().map(|b| b.id).collect(),
    };
    let before = disks();
    let (mut done, mut bytes, mut failed) = (0, 0, 0);
    for id in ids {
        let r = if restore { quarantine::restore(&home, &id) } else { quarantine::purge(&home, &id) };
        match r {
            Ok(o) => {
                done += o.done;
                bytes += o.bytes;
                failed += o.failed.len();
            }
            Err(e) => return json!({"ok": false, "text": e.to_string()}),
        }
    }
    let text = match (restore, failed) {
        (true, 0) => format!("Put back {} ({done} items). Checking your PC again...", fmt::bytes(bytes)),
        (true, n) => format!("Put back {done} items; {n} could not be moved (in use?)."),
        (false, 0) => format!("Emptied. {} of space is free again.{}", fmt::bytes(bytes), before_after(&before, &disks())),
        (false, n) => format!("Freed {}; {n} items could not be removed (in use?).", fmt::bytes(bytes)),
    };
    state.lock().unwrap().message = Some((text.clone(), failed > 0));
    if restore {
        start_scan(state, false);
    }
    json!({"ok": failed == 0, "text": text})
}

/// " Drive C: had 114 GB free, now 121 GB." for each drive that gained at least 10 MB.
fn before_after(before: &[Value], after: &[Value]) -> String {
    let mut out = String::new();
    for a in after {
        if let Some(b) = before.iter().find(|b| b["drive"] == a["drive"]) {
            let (was, now) = (b["free"].as_u64().unwrap_or(0), a["free"].as_u64().unwrap_or(0));
            if now > was + 10 * 1024 * 1024 {
                out.push_str(&format!(" Drive {} had {} free, now {}.", a["drive"].as_str().unwrap_or("?"), fmt::bytes(was), fmt::bytes(now)));
            }
        }
    }
    out
}

/// Explorer needs the quotes around the path only. With the whole argument quoted, which is
/// what `Command::arg` does when there is a space, it ignores it and opens Documents.
#[cfg(windows)]
fn select_arg(path: &str) -> String {
    format!("/select,\"{path}\"")
}

/// Open Explorer at a path, but only one the page was shown (never an arbitrary path).
fn do_reveal(state: &State, req: PathReq) -> Value {
    let known = {
        let s = state.lock().unwrap();
        s.found.iter().flat_map(|f| f.items.iter()).flat_map(|i| i.paths.iter()).any(|p| p.to_string_lossy() == req.path)
            || grew_views(&s.home).as_object().is_some_and(|views| {
                let mut changes = views.values().filter_map(|v| v["changes"].as_array()).flatten();
                changes.any(|c| c["path"].as_str() == Some(req.path.as_str()))
            })
    };
    if !known || !Path::new(&req.path).exists() {
        let text = "That folder is no longer there. Click Check again to refresh the list.";
        state.lock().unwrap().message = Some((text.into(), true));
        return json!({"ok": false, "text": text});
    }
    #[cfg(windows)]
    let r = {
        use std::os::windows::process::CommandExt;
        std::process::Command::new("explorer.exe").raw_arg(select_arg(&req.path)).spawn()
    };
    #[cfg(target_os = "macos")]
    let r = std::process::Command::new("open").arg("-R").arg(&req.path).spawn();
    #[cfg(all(unix, not(target_os = "macos")))]
    let r = std::process::Command::new("xdg-open").arg(Path::new(&req.path).parent().unwrap_or(Path::new("/"))).spawn();
    json!({"ok": r.is_ok()})
}

// ---------- HTTP ----------

struct Request {
    method: String,
    path: String,
    query: String,
    host: String,
    token: String,
    body: Vec<u8>,
}

fn read_request(stream: &mut TcpStream) -> Option<Request> {
    stream.set_read_timeout(Some(Duration::from_secs(10))).ok()?;
    let mut r = BufReader::new(stream.try_clone().ok()?);
    let mut line = String::new();
    r.read_line(&mut line).ok()?;
    let mut parts = line.split_whitespace();
    let method = parts.next()?.to_string();
    let target = parts.next()?.to_string();
    let (path, query) = match target.split_once('?') {
        Some((p, q)) => (p.to_string(), q.to_string()),
        None => (target, String::new()),
    };
    let (mut host, mut token, mut len) = (String::new(), String::new(), 0usize);
    let mut header_bytes = 0;
    loop {
        let mut h = String::new();
        if r.read_line(&mut h).ok()? == 0 {
            break;
        }
        header_bytes += h.len();
        if header_bytes > 32 * 1024 {
            return None;
        }
        let h = h.trim_end();
        if h.is_empty() {
            break;
        }
        if let Some((k, v)) = h.split_once(':') {
            match k.trim().to_ascii_lowercase().as_str() {
                "host" => host = v.trim().to_string(),
                "x-token" => token = v.trim().to_string(),
                "content-length" => len = v.trim().parse().unwrap_or(0),
                _ => {}
            }
        }
    }
    if len > 1 << 20 {
        return None;
    }
    let mut body = vec![0; len];
    r.read_exact(&mut body).ok()?;
    Some(Request { method, path, query, host, token, body })
}

fn respond(stream: &mut TcpStream, status: &str, ctype: &str, body: &[u8]) {
    let head = format!(
        "HTTP/1.1 {status}\r\nContent-Type: {ctype}\r\nContent-Length: {}\r\nCache-Control: no-store\r\nX-Content-Type-Options: nosniff\r\nX-Frame-Options: DENY\r\nReferrer-Policy: no-referrer\r\nConnection: close\r\n\r\n",
        body.len()
    );
    let _ = stream.write_all(head.as_bytes());
    let _ = stream.write_all(body);
}

fn json_reply(stream: &mut TcpStream, v: &Value) {
    respond(stream, "200 OK", "application/json; charset=utf-8", v.to_string().as_bytes());
}

fn handle(mut stream: TcpStream, state: State) {
    let Some(req) = read_request(&mut stream) else { return };
    let (token, port) = {
        let s = state.lock().unwrap();
        (s.token.clone(), s.port)
    };
    let host_ok = req.host == format!("127.0.0.1:{port}") || req.host == format!("localhost:{port}");
    if !host_ok {
        respond(&mut stream, "403 Forbidden", "text/plain", b"wrong host");
        return;
    }
    if req.method == "GET" && req.path == "/" {
        let ok = req.query.split('&').any(|kv| kv == format!("t={token}"));
        if !ok {
            respond(&mut stream, "403 Forbidden", "text/plain; charset=utf-8", "Please open whatgrew again: the link it opened is the only way in.".as_bytes());
            return;
        }
        let page = PAGE.replace("__TOKEN__", &token);
        respond(&mut stream, "200 OK", "text/html; charset=utf-8", page.as_bytes());
        return;
    }
    if !req.path.starts_with("/api/") || req.token != token {
        respond(&mut stream, "403 Forbidden", "text/plain", b"forbidden");
        return;
    }
    state.lock().unwrap().last_seen = Some(Instant::now());
    let body: Value = serde_json::from_slice(&req.body).unwrap_or(Value::Null);
    let reply = match (req.method.as_str(), req.path.as_str()) {
        ("GET", "/api/state") => {
            let s = state.lock().unwrap();
            state_json(&s)
        }
        ("POST", "/api/scan") => {
            start_scan(&state, false);
            json!({"ok": true})
        }
        ("POST", "/api/snapshot") => {
            start_snapshot(&state);
            json!({"ok": true})
        }
        ("POST", "/api/clean") => match serde_json::from_value(body) {
            Ok(r) => do_clean(&state, r),
            Err(_) => json!({"ok": false, "text": "bad request"}),
        },
        ("POST", "/api/restore") | ("POST", "/api/empty") => match serde_json::from_value(body) {
            Ok(r) => do_undo(&state, r, req.path == "/api/restore"),
            Err(_) => json!({"ok": false, "text": "bad request"}),
        },
        ("POST", "/api/reveal") => match serde_json::from_value(body) {
            Ok(r) => do_reveal(&state, r),
            Err(_) => json!({"ok": false, "text": "bad request"}),
        },
        ("POST", "/api/view") => match serde_json::from_value(body) {
            Ok(r) => do_view(&state, r),
            Err(_) => json!({"ok": false, "text": "bad request"}),
        },
        ("POST", "/api/add-drive") => match serde_json::from_value(body) {
            Ok(r) => do_add_drive(&state, r),
            Err(_) => json!({"ok": false, "text": "bad request"}),
        },
        ("POST", "/api/tour-done") => {
            let home = state.lock().unwrap().home.clone();
            let _ = fs::write(home.join("tour_seen"), "1");
            json!({"ok": true})
        }
        ("POST", "/api/install") => {
            let r = match crate::install(false, false, true) {
                Ok(_) => json!({"ok": true, "text": "whatgrew is now in your Start menu, and measures your folders every day at 13:00. You will get a short note once a week if your disk grew a lot."}),
                Err(e) => json!({"ok": false, "text": format!("Could not add it to the Start menu: {e}")}),
            };
            state.lock().unwrap().message = Some((r["text"].as_str().unwrap_or("").into(), !r["ok"].as_bool().unwrap_or(false)));
            r
        }
        ("POST", "/api/dismiss") => {
            state.lock().unwrap().message = None;
            json!({"ok": true})
        }
        ("POST", "/api/quit") => {
            json_reply(&mut stream, &json!({"ok": true}));
            std::process::exit(0);
        }
        _ => {
            respond(&mut stream, "404 Not Found", "text/plain", b"not found");
            return;
        }
    };
    json_reply(&mut stream, &reply);
}

/// A random token from the OS-seeded hasher keys (no extra crate needed).
fn make_token() -> String {
    use std::hash::{BuildHasher, Hasher};
    let mut out = String::new();
    for i in 0..2u64 {
        let mut h = std::collections::hash_map::RandomState::new().build_hasher();
        h.write_u64(i ^ SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_nanos() as u64).unwrap_or(0));
        h.write_u32(std::process::id());
        out.push_str(&format!("{:016x}", h.finish()));
    }
    out
}

fn open_browser(url: &str) {
    #[cfg(windows)]
    let _ = std::process::Command::new("rundll32.exe").args(["url.dll,FileProtocolHandler", url]).spawn();
    #[cfg(target_os = "macos")]
    let _ = std::process::Command::new("open").arg(url).spawn();
    #[cfg(all(unix, not(target_os = "macos")))]
    let _ = std::process::Command::new("xdg-open").arg(url).spawn();
}

pub fn run(home: &Path, cfg: &Config, port: u16, open: bool) -> Result<()> {
    // Undo-box batches past their date are emptied first, as the page promised.
    if cfg.auto_empty_days > 0 {
        let _ = quarantine::purge_older(home, Duration::from_secs(cfg.auto_empty_days * 86400));
    }
    let listener = TcpListener::bind(("127.0.0.1", port))?;
    let port = listener.local_addr()?.port();
    let token = make_token();
    let (found, scanned_at) = match load_cache(home) {
        Some((f, t)) => (f, Some(t)),
        None => (vec![], None),
    };
    let state: State = Arc::new(Mutex::new(Shared {
        home: home.to_path_buf(),
        cfg: cfg.clone(),
        token: token.clone(),
        port,
        found,
        scanned_at,
        scanning: None,
        snapping: None,
        message: None,
        last_seen: None,
    }));
    start_scan(&state, snapshot_due(home));

    let url = format!("http://127.0.0.1:{port}/?t={token}");
    println!("whatgrew is open in your web browser.");
    println!("If it did not open, paste this address into your browser:\n\n  {url}\n");
    println!("Close this window (or press Ctrl+C) to stop. It also stops by itself a couple of minutes after you close the page.");
    if open {
        open_browser(&url);
    }

    let watch = state.clone();
    std::thread::spawn(move || {
        let started = Instant::now();
        loop {
            std::thread::sleep(Duration::from_secs(10));
            let s = watch.lock().unwrap();
            let idle = match s.last_seen {
                Some(t) => t.elapsed() > IDLE_EXIT,
                None => started.elapsed() > Duration::from_secs(600),
            };
            if idle && s.scanning.is_none() && s.snapping.is_none() {
                std::process::exit(0);
            }
        }
    });

    for stream in listener.incoming().flatten() {
        let st = state.clone();
        std::thread::spawn(move || handle(stream, st));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn friendly_names() {
        let h = paths::home().unwrap();
        let p = h.join("AppData").join("Local").join("BraveSoftware").join("Brave-Browser").join("Cache");
        assert_eq!(friendly_path(&p.to_string_lossy()), "BraveSoftware › Cache");
        let q = h.join("Downloads");
        assert_eq!(friendly_path(&q.to_string_lossy()), "Downloads");
        assert!(rules::RULES.iter().all(|r| !plain(r).what.contains('\u{2014}') && !plain(r).title.contains('\u{2014}')));
    }

    #[test]
    fn token_is_long_and_varies() {
        let a = make_token();
        assert_eq!(a.len(), 32);
        assert_ne!(a, make_token());
    }

    /// Start the real server on a free port and check the security gates and the clean flow.
    #[test]
    fn server_gates_and_clean_flow() {
        let home = tempfile::tempdir().unwrap();
        let parent = tempfile::tempdir().unwrap();
        let root = parent.path().join("cache");
        fs::create_dir_all(root.join("junk")).unwrap();
        fs::write(root.join("junk/a.bin"), vec![0u8; 2048]).unwrap();
        let item = Item {
            label: "junk".into(),
            root: root.clone(),
            paths: vec![root.join("junk")],
            bytes: 2048,
            files: 1,
            newest: None,
            cleanable: true,
            note: None,
            suggested: true,
        };
        let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
        let port = listener.local_addr().unwrap().port();
        let state: State = Arc::new(Mutex::new(Shared {
            home: home.path().to_path_buf(),
            cfg: Config { roots: vec![], project_roots: vec![], ..Config::default() },
            token: "tok".into(),
            port,
            found: vec![Found { rule: rules::find_rule("temp").unwrap(), roots: vec![root.clone()], items: vec![item] }],
            scanned_at: Some(Utc::now()),
            scanning: None,
            snapping: None,
            message: None,
            last_seen: None,
        }));
        let st = state.clone();
        std::thread::spawn(move || {
            for s in listener.incoming().flatten() {
                let st = st.clone();
                std::thread::spawn(move || handle(s, st));
            }
        });
        let call = |method: &str, path: &str, host: &str, token: &str, body: &str| -> String {
            let mut c = TcpStream::connect(("127.0.0.1", port)).unwrap();
            write!(c, "{method} {path} HTTP/1.1\r\nHost: {host}\r\nX-Token: {token}\r\nContent-Length: {}\r\n\r\n{body}", body.len()).unwrap();
            let mut out = String::new();
            c.read_to_string(&mut out).unwrap();
            out
        };
        let host = format!("127.0.0.1:{port}");
        assert!(call("GET", "/api/state", "evil.example:80", "tok", "").starts_with("HTTP/1.1 403"), "DNS rebinding blocked");
        assert!(call("GET", "/api/state", &host, "wrong", "").starts_with("HTTP/1.1 403"), "token required");
        assert!(call("GET", "/", &host, "", "").starts_with("HTTP/1.1 403"), "page needs the token link");
        let page = call("GET", "/?t=tok", &host, "", "");
        assert!(page.starts_with("HTTP/1.1 200") && !page.contains("__TOKEN__"), "token injected");

        let st = call("GET", "/api/state", &host, "tok", "");
        assert!(st.contains("Old temporary files"), "plain-language title");
        // Only real drives can be shown or added.
        for route in ["/api/view", "/api/add-drive"] {
            let out = call("POST", route, &host, "tok", "{\"drive\":\"nope\"}");
            assert!(out.contains("no such drive"), "{out}");
        }
        let key = format!("temp|{}|{}", root.display(), root.join("junk").display()).replace('\\', "\\\\");
        let out = call("POST", "/api/clean", &host, "tok", &format!("{{\"keys\":[\"{key}\"]}}"));
        assert!(out.contains("\"ok\":true"), "{out}");
        assert!(!root.join("junk").exists(), "moved to the undo box");
        // A key the scan never produced does nothing.
        let out = call("POST", "/api/clean", &host, "tok", "{\"keys\":[\"temp|x|C:\\\\Windows\"]}");
        assert!(out.contains("\"ok\":false"));
        let out = call("POST", "/api/restore", &host, "tok", "{\"id\":null}");
        assert!(out.contains("Put back"), "{out}");
        assert!(root.join("junk/a.bin").exists());
        // Both steps are in the activity log; nothing was freed yet.
        let ev = crate::activity::read(home.path());
        assert_eq!(ev.iter().map(|e| e.what.as_str()).collect::<Vec<_>>(), ["removed", "put back"]);
        let st = call("GET", "/api/state", &host, "tok", "");
        assert!(st.contains("\"freed_total\":0") && st.contains("\"tour\":true"), "{st}");
        assert!(call("POST", "/api/tour-done", &host, "tok", "{}").contains("\"ok\":true"));
        assert!(call("GET", "/api/state", &host, "tok", "").contains("\"tour\":false"));
    }

    #[cfg(windows)]
    #[test]
    fn explorer_gets_quotes_around_the_path_only() {
        assert_eq!(select_arg(r"D:\Github Uploads\data"), "/select,\"D:\\Github Uploads\\data\"");
    }

    #[cfg(windows)]
    #[test]
    fn drives_are_told_apart() {
        assert_eq!(drive_of(Path::new(r"d:\x")), "D:");
        assert!(on_drive(Path::new(r"C:\x"), "") && !on_drive(Path::new(r"C:\x"), "D:"));
        assert_eq!(friendly_path(r"D:\"), "Drive D:");
        assert_eq!(friendly_path(r"D:\Games"), "D: › Games");
        let cfg = |r: &str, p: &str| Config { roots: vec![r.into()], project_roots: vec![p.into()], ..Config::default() };
        assert!(covers(&cfg(r"D:\", r"D:\code"), "D:"));
        assert!(!covers(&cfg(r"D:\", r"C:\Users\me"), "D:"), "projects on D: are not searched");
    }

    /// A drive added later is compared from its own first snapshot, not reported as growth.
    #[cfg(windows)]
    #[test]
    fn a_new_drive_is_not_growth() {
        use snapshot::{Rec, RootRec, Snapshot};
        const GB: u64 = 1 << 30;
        let home = tempfile::tempdir().unwrap();
        let save = |days_ago: i64, roots: &[(&str, u64)]| {
            let s = Snapshot {
                version: 1,
                taken_at: Utc::now() - chrono::Duration::days(days_ago),
                min_bytes: 0,
                max_depth: 9,
                recent_days: 7,
                roots: roots
                    .iter()
                    .map(|(p, b)| RootRec { path: p.to_string(), bytes: *b, files: 1, errors: 0, seconds: 0.0, recent: GB })
                    .collect(),
                dirs: roots.iter().map(|(p, b)| Rec { p: p.to_string(), b: *b, r: GB }).collect(),
            };
            s.save_in(&snapshot::dir_in(home.path())).unwrap();
        };
        save(9, &[(r"C:\u", 10 * GB)]);
        save(2, &[(r"C:\u", 12 * GB), (r"D:\", 100 * GB)]);
        let v = grew_views(home.path());
        assert_eq!((v["C:"]["total"].as_u64(), v["C:"]["mode"].as_str()), (Some(2 * GB), Some("compare")));
        assert_eq!((v["D:"]["total"].as_u64(), v["D:"]["mode"].as_str()), (Some(GB), Some("new-files")));
        assert_eq!(v[""]["total"].as_u64(), Some(2 * GB), "100 GB on D: is not growth");
        assert_eq!(v[""]["waiting"], json!(["D:"]));
        save(0, &[(r"C:\u", 12 * GB), (r"D:\", 103 * GB)]);
        let v = grew_views(home.path());
        assert_eq!((v["D:"]["total"].as_u64(), v["D:"]["mode"].as_str()), (Some(3 * GB), Some("compare")));
    }
}
