//! whatgrew: see what grew on your disk, then clean developer and ML caches safely, with undo.

mod config;
mod diff;
mod fmt;
mod paths;
mod projects;
mod quarantine;
mod rules;
mod size;
mod snapshot;
mod tui;
mod web;
mod activity;
mod notify;

use anyhow::{bail, Context, Result};
use clap::{Parser, Subcommand};
use config::Config;
use rules::{Found, Safety};
use std::fs;
use std::path::PathBuf;
use std::time::Instant;

#[derive(Parser)]
#[command(name = "whatgrew", version, about = "See what grew on your disk, then clean dev and ML caches safely, with undo.")]
struct Cli {
    #[command(subcommand)]
    cmd: Option<Cmd>,
}

#[derive(Subcommand)]
enum Cmd {
    /// Open the app in your web browser (the default).
    Web {
        /// Port to listen on (127.0.0.1 only). 0 picks a free one.
        #[arg(long, default_value_t = 0)]
        port: u16,
        /// Do not open a browser window.
        #[arg(long)]
        no_open: bool,
    },
    /// Copy whatgrew to your user programs folder, add it to the Start menu and take a
    /// snapshot every day at 13:00 (which also sends the weekly note).
    Install {
        /// Undo it: remove the shortcut, the daily task and the installed copy.
        #[arg(long)]
        remove: bool,
        /// Show what would happen without doing it.
        #[arg(long)]
        print: bool,
        /// Do not measure your folders every day (no Task Scheduler entry, no weekly note).
        #[arg(long)]
        no_daily: bool,
    },
    /// Write a report you can share to help improve whatgrew: sizes per category only, no file
    /// or folder names. Changes nothing.
    Report {
        /// Where to save it.
        #[arg(long, default_value = "whatgrew-report.txt")]
        out: PathBuf,
    },
    /// Show this week's note now, if there is one (or a sample with --sample).
    Note {
        #[arg(long)]
        sample: bool,
    },
    /// Open the interactive view in this terminal.
    #[command(alias = "ui")]
    Tui,
    /// Measure the configured folders and save a snapshot.
    Snap {
        /// Folders to measure instead of the configured ones.
        #[arg(long = "root")]
        roots: Vec<PathBuf>,
        /// Also purge quarantine batches older than this (e.g. 7d). Handy for a scheduled task.
        #[arg(long)]
        purge_older: Option<String>,
    },
    /// Show what grew between two snapshots.
    Grew {
        /// Compare the newest snapshot with the one at least this old (e.g. 1d, 7d, 2w).
        #[arg(long, default_value = "7d")]
        since: String,
        /// Hide changes smaller than this many MB.
        #[arg(long, default_value_t = 100)]
        min_mb: u64,
        /// Take a fresh snapshot first and compare against it.
        #[arg(long)]
        now: bool,
        /// Show what was written in the week before the newest snapshot (works with one snapshot).
        #[arg(long)]
        recent: bool,
        #[arg(long)]
        json: bool,
        #[arg(long, default_value_t = 25)]
        top: usize,
    },
    /// List cleanable caches and their sizes. Nothing is changed.
    Scan {
        /// Show every item, not just rule totals.
        #[arg(long, short)]
        items: bool,
        /// Skip the search for old project build folders.
        #[arg(long)]
        no_projects: bool,
        #[arg(long)]
        json: bool,
    },
    /// Clean caches. Prints the plan unless --yes is given.
    Clean {
        /// Rule ids (see `whatgrew rules`), optionally narrowed as id:text, e.g. hf:Qwen
        targets: Vec<String>,
        /// Actually do it (move to quarantine).
        #[arg(long)]
        yes: bool,
        /// Delete straight away instead of quarantining. Cannot be undone.
        #[arg(long)]
        permanent: bool,
        /// Add every suggested item: safe caches, superseded versions and old project folders.
        #[arg(long)]
        suggested: bool,
    },
    /// List, restore or purge quarantined items.
    Quarantine {
        #[command(subcommand)]
        action: Option<QAction>,
    },
    /// List the built-in cache rules and where they look on this PC.
    Rules,
    /// Show or change settings.
    Config {
        #[arg(long)]
        add_root: Vec<PathBuf>,
        #[arg(long)]
        remove_root: Vec<PathBuf>,
        #[arg(long)]
        add_project_root: Vec<PathBuf>,
        #[arg(long)]
        remove_project_root: Vec<PathBuf>,
        /// Leave projects alone unless untouched for this many days.
        #[arg(long)]
        project_age_days: Option<f64>,
    },
    /// Take a snapshot every day with Windows Task Scheduler.
    Schedule {
        /// Time of day, HH:MM.
        #[arg(long, default_value = "13:00")]
        at: String,
        /// Remove the scheduled task instead.
        #[arg(long)]
        remove: bool,
        /// Print the schtasks command without running it.
        #[arg(long)]
        print: bool,
    },
}

#[derive(Subcommand)]
enum QAction {
    List,
    /// Put a batch back where it came from.
    Restore { id: String },
    /// Delete a batch for good, or every batch older than --older-than.
    Purge {
        id: Option<String>,
        #[arg(long)]
        older_than: Option<String>,
        #[arg(long)]
        yes: bool,
    },
}

fn main() -> Result<()> {
    let cli = Cli::parse();
    let home = paths::data_dir();
    let cfg = Config::load(&home);
    match cli.cmd.unwrap_or(Cmd::Web { port: 0, no_open: false }) {
        Cmd::Web { port, no_open } => web::run(&home, &cfg, port, !no_open),
        Cmd::Tui => tui::run(&home, &cfg),
        Cmd::Install { remove, print, no_daily } => install(remove, print, !no_daily).map(|lines| lines.iter().for_each(|l| println!("{l}"))),
        Cmd::Report { out } => {
            let text = report_text(&cfg);
            fs::write(&out, &text)?;
            print!("{text}");
            println!("\nSaved to {}. It has sizes per category only, no file or folder names. Paste it into a new issue at https://github.com/ralegionc/what-grew/issues to help.", out.display());
            Ok(())
        }
        Cmd::Note { sample } => {
            match (sample, notify::weekly_text(&home)) {
                (true, _) => notify::show("whatgrew", "Your disk grew 6.1 GB this week, mostly Ollama › updates_v2 (+1.9 GB). Open whatgrew to see what can go."),
                (false, Some(t)) => notify::show("whatgrew", &t),
                (false, None) => println!("Nothing to report: less than 2 GB of growth over the last week, or not a week of snapshots yet."),
            }
            Ok(())
        }
        Cmd::Snap { roots, purge_older } => {
            let roots = if roots.is_empty() { cfg.roots.clone() } else { roots };
            let s = take_snapshot(&home, &cfg, &roots)?;
            println!("Snapshot of {} in {} folders saved: {}", fmt::bytes(s.total()), s.dirs.len(), s.taken_at.with_timezone(&chrono::Local).format("%Y-%m-%d %H:%M"));
            let age = purge_older.or((cfg.auto_empty_days > 0).then(|| format!("{}d", cfg.auto_empty_days)));
            if let Some(age) = age {
                let o = quarantine::purge_older(&home, fmt::parse_duration(&age)?)?;
                if o.done > 0 {
                    println!("Purged {} quarantined items older than {age}, freeing {}", o.done, fmt::bytes(o.bytes));
                }
            }
            if cfg.weekly_note {
                notify::weekly(&home);
            }
            Ok(())
        }
        Cmd::Grew { since, min_mb, now, recent, json, top } => grew(&home, &cfg, &since, min_mb, now, recent, json, top),
        Cmd::Scan { items, no_projects, json } => scan(&cfg, items, no_projects, json),
        Cmd::Clean { targets, yes, permanent, suggested } => clean(&home, &cfg, &targets, yes, permanent, suggested),
        Cmd::Quarantine { action } => quarantine_cmd(&home, action.unwrap_or(QAction::List)),
        Cmd::Rules => {
            for r in rules::RULES.iter().chain(std::iter::once(&rules::PROJECTS)) {
                println!("{:<12} {:<34} {:<11} {}", r.id, r.name, r.safety.label(), r.group);
                let roots = if r.id == "projects" { cfg.project_roots.clone() } else { rules::resolve_roots(r) };
                for p in roots {
                    println!("{:>14}{}", "", p.display());
                }
            }
            Ok(())
        }
        Cmd::Config { add_root, remove_root, add_project_root, remove_project_root, project_age_days } => {
            let mut c = cfg.clone();
            let changed = !(add_root.is_empty() && remove_root.is_empty() && add_project_root.is_empty() && remove_project_root.is_empty() && project_age_days.is_none());
            edit_list(&mut c.roots, add_root, &remove_root)?;
            edit_list(&mut c.project_roots, add_project_root, &remove_project_root)?;
            if let Some(d) = project_age_days {
                c.project_age_days = d;
            }
            if changed {
                c.save(&home)?;
            }
            println!("Data folder: {}", home.display());
            println!("{}", serde_json::to_string_pretty(&c)?);
            Ok(())
        }
        Cmd::Schedule { at, remove, print } => schedule(&at, remove, print, &std::env::current_exe()?),
    }
}

fn edit_list(list: &mut Vec<PathBuf>, add: Vec<PathBuf>, remove: &[PathBuf]) -> Result<()> {
    for p in add {
        if !p.is_dir() {
            bail!("{} is not a folder", p.display());
        }
        let p = std::path::absolute(&p)?;
        if !list.iter().any(|x| paths::key(x) == paths::key(&p)) {
            list.push(p);
        }
    }
    list.retain(|x| !remove.iter().any(|r| paths::key(r) == paths::key(x)));
    Ok(())
}

pub fn take_snapshot(home: &std::path::Path, cfg: &Config, roots: &[PathBuf]) -> Result<snapshot::Snapshot> {
    if roots.is_empty() {
        bail!("no folders to measure; add one with `whatgrew config --add-root <folder>`");
    }
    let s = snapshot::take(roots, cfg.min_mb * 1024 * 1024, cfg.depth);
    s.save_in(&snapshot::dir_in(home))?;
    snapshot::prune_in(&snapshot::dir_in(home), cfg.keep_snapshots);
    Ok(s)
}

/// Newest snapshot and a base about `since` older, loaded.
pub fn load_pair(home: &std::path::Path, since: chrono::Duration) -> Result<Option<(snapshot::Snapshot, snapshot::Snapshot)>> {
    let list = snapshot::list_in(&snapshot::dir_in(home));
    let Some(newest) = list.last() else { return Ok(None) };
    let Some(base) = snapshot::pick_base(&list, newest, since) else { return Ok(None) };
    Ok(Some((snapshot::Snapshot::load(&base.path)?, snapshot::Snapshot::load(&newest.path)?)))
}

#[allow(clippy::too_many_arguments)]
fn grew(home: &std::path::Path, cfg: &Config, since: &str, min_mb: u64, now: bool, recent: bool, json: bool, top: usize) -> Result<()> {
    if now {
        eprintln!("Measuring {} folder(s)...", cfg.roots.len());
        take_snapshot(home, cfg, &cfg.roots)?;
    }
    let since = chrono::Duration::from_std(fmt::parse_duration(since)?)?;
    let min = min_mb * 1024 * 1024;
    let pair = if recent { None } else { load_pair(home, since)? };
    let d = match pair {
        Some((old, new)) => diff::diff(&old, &new, min),
        None => {
            let list = snapshot::list_in(&snapshot::dir_in(home));
            let Some(newest) = list.last() else {
                println!("No snapshots yet. Run `whatgrew snap` (about 20 s), then `whatgrew grew` again.");
                return Ok(());
            };
            let s = snapshot::Snapshot::load(&newest.path)?;
            if s.recent_days == 0 {
                println!("Need two snapshots to compare. Run `whatgrew snap` again later, or `whatgrew schedule`.");
                return Ok(());
            }
            if !json {
                println!("Only one snapshot, so this shows files created in the {} days before it.", s.recent_days);
                println!("Deleted files and files that only grew in place are not visible this way;");
                println!("a second snapshot gives the true change.\n");
            }
            diff::recent(&s, min)
        }
    };    if json {
        println!("{}", serde_json::to_string_pretty(&d)?);
        return Ok(());
    }
    let rule_roots = rules::all_roots();
    let local = |t: chrono::DateTime<chrono::Utc>| t.with_timezone(&chrono::Local).format("%a %d %b %H:%M").to_string();
    println!("From {} to {} ({})", local(d.from), local(d.to), fmt::span((d.to - d.from).num_seconds() as f64 / 86400.0));
    for r in &d.roots {
        println!("  {:<40} {:>10}  now {}", r.path, fmt::signed(r.delta), fmt::bytes(r.now));
    }
    println!();
    if d.changes.is_empty() {
        println!("No folder changed by more than {min_mb} MB.");
    }
    for c in d.changes.iter().take(top) {
        let rule = rules::rule_for(std::path::Path::new(&c.path), &rule_roots).map(|r| format!("  [{}]", r.id)).unwrap_or_default();
        let tag = match c.kind {
            diff::ChangeKind::New => " (new)",
            diff::ChangeKind::Gone => " (gone)",
            diff::ChangeKind::Elsewhere => " (spread inside)",
            diff::ChangeKind::Folder => "",
        };
        println!("{:>10}  {}{}{}", fmt::signed(c.delta), c.path, tag, rule);
    }
    Ok(())
}

pub fn discover(cfg: &Config, with_projects: bool) -> Vec<Found> {
    let all = std::sync::Mutex::new(Vec::new());
    discover_each(cfg, with_projects, |f| all.lock().unwrap().push(f));
    let mut f = all.into_inner().unwrap();
    f.sort_by_key(|f| std::cmp::Reverse(f.bytes()));
    f
}

/// Run every rule (and the project search) in parallel, handing each result to `on` as soon
/// as it is ready, so a UI can fill in progressively. Set WHATGREW_TIMING=1 to print timings.
pub fn discover_each(cfg: &Config, with_projects: bool, on: impl Fn(Found) + Sync) {
    use rayon::prelude::*;
    let timing = std::env::var_os("WHATGREW_TIMING").is_some();
    let kept = quarantine::kept(&paths::data_dir());
    let on = &|mut f: Found| {
        quarantine::apply_kept(&kept, &mut f);
        on(f)
    };
    rayon::join(
        || {
            rules::RULES.par_iter().for_each(|r| {
                let t0 = Instant::now();
                let found = rules::discover(r);
                if timing {
                    eprintln!("{:>7.2}s  {}", t0.elapsed().as_secs_f64(), r.id);
                }
                if let Some(f) = found.filter(|f| !f.items.is_empty()) {
                    on(f);
                }
            })
        },
        || {
            if with_projects {
                let t0 = Instant::now();
                let p = projects::discover(&cfg.project_roots, cfg.project_age_days);
                if timing {
                    eprintln!("{:>7.2}s  projects", t0.elapsed().as_secs_f64());
                }
                if let Some(p) = p.filter(|p| !p.items.is_empty()) {
                    on(p);
                }
            }
        },
    );
}
/// Anonymous scan summary: rule ids, counts and sizes. Never labels or paths, which can hold
/// names of people, projects or files.
pub fn report_text(cfg: &Config) -> String {
    let t0 = Instant::now();
    let found = discover(cfg, true);
    let mut s = format!(
        "whatgrew {} report\nsystem: {} {}\nscan: {:.1} s, {} categories found\n\n{:<16} {:<11} {:>6} {:>10} {:>10} {:>6}\n",
        env!("CARGO_PKG_VERSION"),
        std::env::consts::OS,
        std::env::consts::ARCH,
        t0.elapsed().as_secs_f64(),
        found.len(),
        "category",
        "safety",
        "items",
        "size",
        "suggested",
        "notes"
    );
    for f in &found {
        let sugg: u64 = f.items.iter().filter(|i| i.suggested).map(|i| i.bytes).sum();
        let notes = f.items.iter().filter(|i| i.note.is_some()).count();
        s += &format!(
            "{:<16} {:<11} {:>6} {:>10} {:>10} {:>6}\n",
            f.rule.id,
            f.rule.safety.label(),
            f.items.len(),
            fmt::bytes(f.bytes()),
            fmt::bytes(sugg),
            notes
        );
    }
    s
}

fn scan(cfg: &Config, items: bool, no_projects: bool, json: bool) -> Result<()> {
    let t0 = Instant::now();
    let found = discover(cfg, !no_projects);
    if json {
        let v: Vec<_> = found
            .iter()
            .map(|f| serde_json::json!({"id": f.rule.id, "name": f.rule.name, "safety": f.rule.safety, "bytes": f.bytes(), "items": f.items}))
            .collect();
        println!("{}", serde_json::to_string_pretty(&v)?);
        return Ok(());
    }
    let mut cleanable = 0;
    for f in &found {
        if f.rule.safety != Safety::Manual {
            cleanable += f.bytes();
        }
        println!("{:>10}  {:<12} {:<36} {}", fmt::bytes(f.bytes()), f.rule.id, f.rule.name, f.rule.safety.label());
        if items {
            for i in &f.items {
                let star = if i.suggested { "*" } else { " " };
                let note = i.note.as_deref().map(|n| format!(", {n}")).unwrap_or_default();
                println!("{:>21} {star} {}  ({}{note})", fmt::bytes(i.bytes), i.label, fmt::ago(i.newest));
            }
        }
    }
    println!("\n{} cleanable by whatgrew, scanned in {:.1}s. Nothing was changed.", fmt::bytes(cleanable), t0.elapsed().as_secs_f64());
    let sugg: u64 = found.iter().flat_map(|f| f.items.iter()).filter(|i| i.suggested).map(|i| i.bytes).sum();
    println!("{} of it is suggested (safe caches, superseded versions, old project folders{}).", fmt::bytes(sugg), if items { ", marked *" } else { "" });
    println!("Clean with: whatgrew clean --suggested [--yes], whatgrew clean <id> [--yes], or the interactive view: whatgrew");
    Ok(())
}

fn clean(home: &std::path::Path, cfg: &Config, targets: &[String], yes: bool, permanent: bool, suggested: bool) -> Result<()> {
    if targets.is_empty() && !suggested {
        bail!("name what to clean, e.g. `whatgrew clean pip npm` or `whatgrew clean hf:Qwen`; see `whatgrew scan`");
    }
    let want_projects = suggested || targets.iter().any(|t| t.starts_with("projects"));
    let found = discover(cfg, want_projects);
    let mut picked: Vec<(&str, &rules::Item)> = vec![];
    if suggested {
        for f in &found {
            picked.extend(f.items.iter().filter(|i| i.suggested && i.cleanable).map(|i| (f.rule.id, i)));
        }
    }
    for t in targets {
        let (id, filter) = match t.split_once(':') {
            Some((a, b)) => (a, Some(b.to_lowercase())),
            None => (t.as_str(), None),
        };
        let rule = rules::find_rule(id).with_context(|| format!("unknown rule '{id}'; see `whatgrew rules`"))?;
        if rule.safety == Safety::Manual {
            println!("{} is not cleaned by whatgrew. Use:", rule.name);
            for c in rule.commands {
                println!("    {c}");
            }
            continue;
        }
        let Some(f) = found.iter().find(|f| f.rule.id == rule.id) else {
            println!("{}: nothing found", rule.name);
            continue;
        };
        let before = picked.len();
        let already: Vec<*const rules::Item> = picked.iter().map(|(_, i)| *i as *const _).collect();
        picked.extend(
            f.items
                .iter()
                .filter(|i| i.cleanable && !already.contains(&(*i as *const _)))
                .filter(|i| filter.as_ref().is_none_or(|q| i.label.to_lowercase().contains(q)))
                .map(|i| (rule.id, i)),
        );
        if picked.len() == before {
            println!("{}: no item matches '{}'", rule.name, filter.unwrap_or_default());
        }
    }
    if picked.is_empty() {
        return Ok(());
    }
    let total: u64 = picked.iter().map(|(_, i)| i.bytes).sum();
    println!("Plan:");
    for (id, i) in &picked {
        let note = i.note.as_deref().map(|n| format!("  ({n})")).unwrap_or_default();
        println!("{:>10}  [{id}] {}{note}", fmt::bytes(i.bytes), i.label);
    }
    println!("{:>10}  total", fmt::bytes(total));
    if !yes {
        println!("\nDry run, nothing changed. Add --yes to move these to quarantine (undo with `whatgrew quarantine restore`).");
        return Ok(());
    }
    let o = if permanent { quarantine::delete_now(&picked)? } else { quarantine::quarantine(home, &picked)? };
    if permanent {
        activity::log(home, "deleted", o.bytes, o.done);
    }
    report(&o, permanent);
    Ok(())
}

fn report(o: &quarantine::Outcome, permanent: bool) {
    if permanent {
        println!("Deleted {} paths, freed {}.", o.done, fmt::bytes(o.bytes));
    } else if let Some(id) = &o.batch {
        println!("Moved {} paths ({}) to quarantine batch {id}.", o.done, fmt::bytes(o.bytes));
        println!("Undo: whatgrew quarantine restore {id}");
        println!("Free the space now: whatgrew quarantine purge {id} --yes  (otherwise keep it as long as you like)");
    }
    for (p, e) in o.failed.iter().take(10) {
        println!("  skipped {} ({e})", p.display());
    }
    if o.failed.len() > 10 {
        println!("  ...and {} more skipped (usually files in use)", o.failed.len() - 10);
    }
}

fn quarantine_cmd(home: &std::path::Path, a: QAction) -> Result<()> {
    match a {
        QAction::List => {
            let l = quarantine::list(home);
            if l.is_empty() {
                println!("Quarantine is empty.");
            }
            for b in l {
                let age = (chrono::Utc::now() - b.created).num_seconds() as f64 / 86400.0;
                println!("{}  {:>10}  {} items  {} ago", b.id, fmt::bytes(b.stored_bytes()), b.stored_count(), fmt::span(age));
                for e in b.entries.iter().filter(|e| e.state == quarantine::State::Stored).take(5) {
                    println!("      {}", e.original.display());
                }
            }
        }
        QAction::Restore { id } => {
            let o = quarantine::restore(home, &id)?;
            println!("Restored {} paths ({}).", o.done, fmt::bytes(o.bytes));
            for (p, e) in &o.failed {
                println!("  failed {} ({e})", p.display());
            }
        }
        QAction::Purge { id, older_than, yes } => {
            if !yes {
                bail!("purging deletes for good; add --yes");
            }
            let o = match (id, older_than) {
                (Some(id), _) => quarantine::purge(home, &id)?,
                (None, Some(age)) => quarantine::purge_older(home, fmt::parse_duration(&age)?)?,
                (None, None) => bail!("give a batch id or --older-than 7d"),
            };
            println!("Purged {} paths, freed {}.", o.done, fmt::bytes(o.bytes));
            for (p, e) in &o.failed {
                println!("  failed {} ({e})", p.display());
            }
        }
    }
    Ok(())
}

/// Where `install` puts things: (installed exe, Start menu shortcut).
pub fn install_paths() -> Option<(PathBuf, PathBuf)> {
    let local = std::env::var_os("LOCALAPPDATA")?;
    let roaming = std::env::var_os("APPDATA")?;
    Some((
        PathBuf::from(local).join("Programs").join("whatgrew").join("whatgrew.exe"),
        PathBuf::from(roaming).join(r"Microsoft\Windows\Start Menu\Programs\whatgrew.lnk"),
    ))
}

pub fn is_installed() -> bool {
    install_paths().is_some_and(|(exe, lnk)| exe.exists() && lnk.exists())
}

/// Install or remove; returns what was done (or would be, with `print`), in plain words.
pub fn install(remove: bool, print: bool, daily: bool) -> Result<Vec<String>> {
    if !cfg!(windows) {
        bail!("install is for Windows; on Linux or macOS put whatgrew on your PATH");
    }
    let (exe, lnk) = install_paths().ok_or_else(|| anyhow::anyhow!("LOCALAPPDATA or APPDATA is not set"))?;
    let me = std::env::current_exe()?;
    let mut said = vec![];
    if remove {
        said.push(format!("Remove the Start menu shortcut {}", lnk.display()));
        if daily {
            said.push("Remove the daily whatgrew-snapshot task".into());
        }
        said.push(format!("Remove {}", exe.display()));
        if !print {
            let _ = fs::remove_file(&lnk);
            if daily {
                let _ = schedule("13:00", true, false, &exe);
            }
            if exe != me {
                let _ = fs::remove_file(&exe);
            }
        }
        return Ok(said);
    }
    said.push(format!("Copy whatgrew to {}", exe.display()));
    said.push(format!("Add a Start menu shortcut {}", lnk.display()));
    if daily {
        said.push("Measure your folders every day at 13:00 (Task Scheduler), with a note once a week if your disk grew".into());
    }
    if print {
        return Ok(said);
    }
    if exe != me {
        fs::create_dir_all(exe.parent().unwrap())?;
        fs::copy(&me, &exe)?;
    }
    // A .lnk through the Windows Script Host; paths travel in environment variables.
    let ps = "$s=(New-Object -ComObject WScript.Shell).CreateShortcut($env:WG_LNK); $s.TargetPath=$env:WG_EXE; $s.Description='See what filled your disk and free up space, with undo'; $s.Save()";
    let st = std::process::Command::new("powershell.exe")
        .args(["-NoProfile", "-NonInteractive", "-Command", ps])
        .env("WG_LNK", &lnk)
        .env("WG_EXE", &exe)
        .status()?;
    if !st.success() {
        bail!("could not create the Start menu shortcut");
    }
    if daily {
        schedule("13:00", false, false, &exe)?;
    }
    Ok(said)
}

fn schedule(at: &str, remove: bool, print: bool, exe: &std::path::Path) -> Result<()> {
    if !cfg!(windows) {
        bail!("scheduling uses Windows Task Scheduler; on Linux or macOS add `whatgrew snap` to cron");
    }
    let args: Vec<String> = if remove {
        ["/Delete", "/TN", "whatgrew-snapshot", "/F"].map(String::from).to_vec()
    } else {
        vec![
            "/Create".into(),
            "/SC".into(),
            "DAILY".into(),
            "/ST".into(),
            at.into(),
            "/TN".into(),
            "whatgrew-snapshot".into(),
            "/TR".into(),
            format!("\"{}\" snap", exe.display()),
            "/F".into(),
        ]
    };
    if print {
        println!("schtasks {}", args.join(" "));
        return Ok(());
    }
    let st = std::process::Command::new("schtasks").args(&args).status()?;
    if !st.success() {
        bail!("schtasks failed");
    }
    Ok(())
}
