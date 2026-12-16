//! Interactive terminal view: What grew / Clean / Quarantine.

use crate::config::Config;
use crate::rules::{self, Found, Rule, Safety};
use crate::{diff, fmt, paths, quarantine, snapshot};
use anyhow::Result;
use ratatui::crossterm::event::{self, Event, KeyCode, KeyEventKind};
use ratatui::prelude::*;
use ratatui::widgets::*;
use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{channel, Receiver, Sender};
use std::time::{Duration, Instant};

#[derive(Clone, Copy, PartialEq, Eq)]
enum Tab {
    Grew,
    Clean,
    Quarantine,
}

#[derive(Clone, Copy)]
enum RowRef {
    Rule(usize),
    Item(usize, usize),
}

enum Modal {
    Clean { permanent: bool },
    Purge(String),
    Restore(String),
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Job {
    Scan,
    Snapshot,
}

enum Done {
    Found(Vec<Found>),
    Snap(std::result::Result<u64, String>),
}

enum Action {
    Clean { permanent: bool },
    Purge(String),
    Restore(String),
}

struct App<'a> {
    home: &'a Path,
    cfg: &'a Config,
    tab: Tab,
    snaps: Vec<snapshot::SnapInfo>,
    base: usize,
    newest: Option<snapshot::Snapshot>,
    diff: Option<diff::Diff>,
    rule_roots: Vec<(&'static Rule, PathBuf)>,
    grew_state: TableState,
    found: Vec<Found>,
    expanded: HashSet<usize>,
    selected: HashSet<(usize, usize)>,
    rows: Vec<RowRef>,
    clean_state: TableState,
    batches: Vec<quarantine::Batch>,
    q_state: TableState,
    modal: Option<Modal>,
    pending: Option<Action>,
    status: String,
    quit: bool,
    /// Show files written in the week before the newest snapshot instead of a comparison.
    recent_view: bool,
    jobs: Vec<(Job, Instant)>,
    tx: Sender<Done>,
    rx: Receiver<Done>,
    tick: usize,
}

const MIN_DELTA: u64 = 50 * 1024 * 1024;

pub fn run(home: &Path, cfg: &Config) -> Result<()> {
    let mut app = App::new(home, cfg);
    app.load_snaps(true);
    app.spawn(Job::Scan);
    if app.snaps.is_empty() {
        app.spawn(Job::Snapshot);
    }
    let mut term = ratatui::init();
    let res = event_loop(&mut term, &mut app);
    ratatui::restore();
    res
}

fn event_loop(term: &mut ratatui::DefaultTerminal, app: &mut App) -> Result<()> {
    loop {
        app.collect_jobs();
        term.draw(|f| draw(f, app))?;
        if let Some(a) = app.pending.take() {
            app.perform(a);
            continue;
        }
        if app.quit {
            return Ok(());
        }
        // Poll so the spinner moves and finished background jobs show up without a key press.
        if event::poll(Duration::from_millis(150))? {
            if let Event::Key(k) = event::read()? {
                if k.kind == KeyEventKind::Press {
                    app.key(k.code);
                }
            }
        } else {
            app.tick = app.tick.wrapping_add(1);
        }
    }
}
impl<'a> App<'a> {
    fn new(home: &'a Path, cfg: &'a Config) -> App<'a> {
        let (tx, rx) = channel();
        App {
            home,
            cfg,
            tab: Tab::Grew,
            snaps: vec![],
            base: 0,
            newest: None,
            diff: None,
            rule_roots: rules::all_roots(),
            grew_state: TableState::default().with_selected(Some(0)),
            found: vec![],
            expanded: HashSet::new(),
            selected: HashSet::new(),
            rows: vec![],
            clean_state: TableState::default().with_selected(Some(0)),
            batches: quarantine::list(home),
            q_state: TableState::default().with_selected(Some(0)),
            modal: None,
            pending: None,
            status: String::new(),
            quit: false,
            recent_view: false,
            jobs: vec![],
            tx,
            rx,
            tick: 0,
        }
    }

    fn running(&self, j: Job) -> bool {
        self.jobs.iter().any(|(x, _)| *x == j)
    }

    /// Start a slow job on a worker thread; the UI stays responsive and shows progress.
    fn spawn(&mut self, j: Job) {
        if self.running(j) {
            return;
        }
        self.jobs.push((j, Instant::now()));
        let tx = self.tx.clone();
        let cfg = self.cfg.clone();
        let home = self.home.to_path_buf();
        std::thread::spawn(move || {
            let done = match j {
                Job::Scan => Done::Found(crate::discover(&cfg, true)),
                Job::Snapshot => Done::Snap(
                    crate::take_snapshot(&home, &cfg, &cfg.roots).map(|s| s.total()).map_err(|e| e.to_string()),
                ),
            };
            let _ = tx.send(done);
        });
    }

    fn collect_jobs(&mut self) {
        while let Ok(done) = self.rx.try_recv() {
            match done {
                Done::Found(f) => {
                    self.jobs.retain(|(j, _)| *j != Job::Scan);
                    self.found = f;
                    self.selected.clear();
                    self.expanded.clear();
                    self.rebuild_rows();
                    let n: u64 =
                        self.found.iter().flat_map(|f| f.items.iter()).filter(|i| i.suggested).map(|i| i.bytes).sum();
                    self.status = format!("Scan done: {} suggested for cleaning. In tab 2, a selects it.", fmt::bytes(n));
                }
                Done::Snap(r) => {
                    self.jobs.retain(|(j, _)| *j != Job::Snapshot);
                    match r {
                        Ok(total) => {
                            self.load_snaps(false);
                            self.status = format!("Snapshot saved: {} measured.", fmt::bytes(total));
                        }
                        Err(e) => self.status = format!("Snapshot failed: {e}"),
                    }
                }
            }
        }
    }

    fn load_snaps(&mut self, pick_default: bool) {
        self.snaps = snapshot::list_in(&snapshot::dir_in(self.home));
        self.newest = self.snaps.last().and_then(|s| snapshot::Snapshot::load(&s.path).ok());
        if self.snaps.len() >= 2 && (pick_default || self.base >= self.snaps.len() - 1) {
            let newest = self.snaps.last().unwrap().clone();
            let base = snapshot::pick_base(&self.snaps, &newest, chrono::Duration::days(7));
            self.base = base.and_then(|b| self.snaps.iter().position(|s| s.path == b.path)).unwrap_or(0);
        }
        self.recompute_diff();
    }

    fn recompute_diff(&mut self) {
        self.diff = None;
        if self.snaps.len() < 2 || self.recent_view {
            if let Some(s) = self.newest.as_ref().filter(|s| s.recent_days > 0) {
                self.diff = Some(diff::recent(s, MIN_DELTA));
                self.grew_state.select(Some(0));
            }
            return;
        }
        let (Some(new), Ok(old)) = (&self.newest, snapshot::Snapshot::load(&self.snaps[self.base].path)) else { return };
        self.diff = Some(diff::diff(&old, new, MIN_DELTA));
        self.grew_state.select(Some(0));
    }

    fn rebuild_rows(&mut self) {
        self.rows.clear();
        for (ri, f) in self.found.iter().enumerate() {
            self.rows.push(RowRef::Rule(ri));
            if self.expanded.contains(&ri) {
                self.rows.extend((0..f.items.len()).map(|ii| RowRef::Item(ri, ii)));
            }
        }
        let n = self.rows.len();
        if let Some(i) = self.clean_state.selected() {
            if i >= n {
                self.clean_state.select(Some(n.saturating_sub(1)));
            }
        }
    }

    fn picked(&self) -> Vec<(&'static str, &rules::Item)> {
        let mut v: Vec<(usize, usize)> = self.selected.iter().copied().collect();
        v.sort();
        v.into_iter().map(|(r, i)| (self.found[r].rule.id, &self.found[r].items[i])).collect()
    }

    fn picked_bytes(&self) -> u64 {
        self.picked().iter().map(|(_, i)| i.bytes).sum()
    }

    fn toggle(&mut self, r: usize, i: usize) {
        let f = &self.found[r];
        if f.rule.safety == Safety::Manual || !f.items[i].cleanable {
            self.status = format!("{} is not cleaned by whatgrew; see the commands on the right.", f.rule.name);
            return;
        }
        if !self.selected.remove(&(r, i)) {
            self.selected.insert((r, i));
        }
    }

    fn move_sel(state: &mut TableState, len: usize, delta: i32) {
        if len == 0 {
            return;
        }
        let i = state.selected().unwrap_or(0) as i32 + delta;
        state.select(Some(i.clamp(0, len as i32 - 1) as usize));
    }

    fn key(&mut self, code: KeyCode) {
        if let Some(m) = self.modal.take() {
            if matches!(code, KeyCode::Char('y') | KeyCode::Enter) {
                self.pending = Some(match m {
                    Modal::Clean { permanent } => Action::Clean { permanent },
                    Modal::Purge(id) => Action::Purge(id),
                    Modal::Restore(id) => Action::Restore(id),
                });
                self.status = "Working...".into();
            }
            return;
        }
        match code {
            KeyCode::Char('q') | KeyCode::Esc => self.quit = true,
            KeyCode::Char('1') => self.tab = Tab::Grew,
            KeyCode::Char('2') => self.tab = Tab::Clean,
            KeyCode::Char('3') => self.tab = Tab::Quarantine,
            KeyCode::Tab => {
                self.tab = match self.tab {
                    Tab::Grew => Tab::Clean,
                    Tab::Clean => Tab::Quarantine,
                    Tab::Quarantine => Tab::Grew,
                }
            }
            KeyCode::Char('s') => self.spawn(Job::Snapshot),
            KeyCode::Char('R') => self.spawn(Job::Scan),
            _ => match self.tab {
                Tab::Grew => self.key_grew(code),
                Tab::Clean => self.key_clean(code),
                Tab::Quarantine => self.key_quarantine(code),
            },
        }
    }

    fn key_grew(&mut self, code: KeyCode) {
        let n = self.diff.as_ref().map(|d| d.changes.len()).unwrap_or(0);
        match code {
            KeyCode::Up | KeyCode::Char('k') => Self::move_sel(&mut self.grew_state, n, -1),
            KeyCode::Down | KeyCode::Char('j') => Self::move_sel(&mut self.grew_state, n, 1),
            KeyCode::PageUp => Self::move_sel(&mut self.grew_state, n, -15),
            KeyCode::PageDown => Self::move_sel(&mut self.grew_state, n, 15),
            KeyCode::Char('[') if self.base > 0 => {
                self.base -= 1;
                self.recompute_diff();
            }
            KeyCode::Char(']') if self.base + 2 < self.snaps.len() => {
                self.base += 1;
                self.recompute_diff();
            }
            KeyCode::Char('w') => {
                self.recent_view = !self.recent_view;
                self.recompute_diff();
            }
            KeyCode::Enter => {
                let Some(c) = self.diff.as_ref().and_then(|d| d.changes.get(self.grew_state.selected().unwrap_or(0))) else { return };
                let Some(rule) = rules::rule_for(Path::new(&c.path), &self.rule_roots) else {
                    self.status = "No cache rule covers this folder; whatgrew will not touch it.".into();
                    return;
                };
                if let Some(ri) = self.found.iter().position(|f| f.rule.id == rule.id) {
                    self.expanded.insert(ri);
                    self.rebuild_rows();
                    let row = self.rows.iter().position(|r| matches!(r, RowRef::Rule(x) if *x == ri));
                    self.clean_state.select(row);
                    self.tab = Tab::Clean;
                } else {
                    self.status = format!("{}: nothing left to clean. Press R to rescan.", rule.name);
                }
            }
            _ => {}
        }
    }

    fn key_clean(&mut self, code: KeyCode) {
        let n = self.rows.len();
        let cur = self.clean_state.selected().and_then(|i| self.rows.get(i).copied());
        match code {
            KeyCode::Up | KeyCode::Char('k') => Self::move_sel(&mut self.clean_state, n, -1),
            KeyCode::Down | KeyCode::Char('j') => Self::move_sel(&mut self.clean_state, n, 1),
            KeyCode::PageUp => Self::move_sel(&mut self.clean_state, n, -15),
            KeyCode::PageDown => Self::move_sel(&mut self.clean_state, n, 15),
            KeyCode::Right | KeyCode::Char('l') | KeyCode::Enter => {
                if let Some(RowRef::Rule(r)) = cur {
                    if !self.expanded.insert(r) && code == KeyCode::Enter {
                        self.expanded.remove(&r);
                    }
                    self.rebuild_rows();
                }
            }
            KeyCode::Left | KeyCode::Char('h') => {
                let r = match cur {
                    Some(RowRef::Rule(r)) | Some(RowRef::Item(r, _)) => r,
                    None => return,
                };
                self.expanded.remove(&r);
                self.rebuild_rows();
                let row = self.rows.iter().position(|x| matches!(x, RowRef::Rule(y) if *y == r));
                self.clean_state.select(row);
            }
            KeyCode::Char(' ') => match cur {
                Some(RowRef::Item(r, i)) => {
                    self.toggle(r, i);
                    Self::move_sel(&mut self.clean_state, n, 1);
                }
                Some(RowRef::Rule(r)) => {
                    let f = &self.found[r];
                    if f.rule.safety == Safety::Manual {
                        self.status = format!("{} is not cleaned by whatgrew; see the commands on the right.", f.rule.name);
                        return;
                    }
                    let all: Vec<(usize, usize)> =
                        (0..f.items.len()).filter(|i| f.items[*i].cleanable).map(|i| (r, i)).collect();
                    if all.iter().all(|k| self.selected.contains(k)) {
                        all.iter().for_each(|k| {
                            self.selected.remove(k);
                        });
                    } else {
                        self.selected.extend(all);
                    }
                }
                None => {}
            },
            KeyCode::Char('a') => {
                for (r, f) in self.found.iter().enumerate() {
                    let sugg = (0..f.items.len()).filter(|i| f.items[*i].suggested && f.items[*i].cleanable);
                    self.selected.extend(sugg.map(|i| (r, i)));
                }
                self.status =
                    format!("Selected the suggestions ({}). Review them, then c to quarantine.", fmt::bytes(self.picked_bytes()));
            }
            KeyCode::Char('x') => self.selected.clear(),
            KeyCode::Char('c') | KeyCode::Char('D') => {
                if self.running(Job::Scan) {
                    self.status = "Wait for the scan to finish.".into();
                } else if self.selected.is_empty() {
                    self.status = "Nothing selected. Space selects an item or a whole rule; a selects the suggestions.".into();
                } else {
                    self.modal = Some(Modal::Clean { permanent: code == KeyCode::Char('D') });
                }
            }
            _ => {}
        }
    }

    fn key_quarantine(&mut self, code: KeyCode) {
        let n = self.batches.len();
        let cur = self.q_state.selected().and_then(|i| self.batches.get(i)).map(|b| b.id.clone());
        match code {
            KeyCode::Up | KeyCode::Char('k') => Self::move_sel(&mut self.q_state, n, -1),
            KeyCode::Down | KeyCode::Char('j') => Self::move_sel(&mut self.q_state, n, 1),
            KeyCode::Char('r') => self.modal = cur.map(Modal::Restore),
            KeyCode::Char('p') => self.modal = cur.map(Modal::Purge),
            _ => {}
        }
    }

    fn perform(&mut self, a: Action) {
        match a {
            Action::Clean { permanent } => {
                let affected: HashSet<usize> = self.selected.iter().map(|(r, _)| *r).collect();
                let res = {
                    let picked = self.picked();
                    if permanent {
                        quarantine::delete_now(&picked)
                    } else {
                        quarantine::quarantine(self.home, &picked)
                    }
                };
                match res {
                    Ok(o) => {
                        let skipped = if o.failed.is_empty() {
                            String::new()
                        } else {
                            format!(" Skipped {} in use.", o.failed.len())
                        };
                        self.status = if permanent {
                            format!("Deleted {} paths, freed {}.{skipped}", o.done, fmt::bytes(o.bytes))
                        } else {
                            format!(
                                "Moved {} to quarantine. Undo in tab 3; purge there to free the space.{skipped}",
                                fmt::bytes(o.bytes)
                            )
                        };
                    }
                    Err(e) => self.status = format!("Nothing done: {e}"),
                }
                // Refresh only what changed.
                for r in affected {
                    let rule = self.found[r].rule;
                    if rule.id == rules::PROJECTS.id {
                        let gone: HashSet<usize> = self.selected.iter().filter(|(x, _)| *x == r).map(|(_, i)| *i).collect();
                        let items = std::mem::take(&mut self.found[r].items);
                        self.found[r].items =
                            items.into_iter().enumerate().filter(|(i, _)| !gone.contains(i)).map(|(_, it)| it).collect();
                    } else if let Some(f) = rules::discover(rule) {
                        self.found[r] = f;
                    } else {
                        self.found[r].items.clear();
                    }
                }
                self.selected.clear();
                self.rebuild_rows();
                self.batches = quarantine::list(self.home);
            }
            Action::Purge(id) => {
                self.status = match quarantine::purge(self.home, &id) {
                    Ok(o) => format!("Purged batch {id}: freed {}.", fmt::bytes(o.bytes)),
                    Err(e) => format!("Purge failed: {e}"),
                };
                self.batches = quarantine::list(self.home);
                Self::move_sel(&mut self.q_state, self.batches.len(), 0);
            }
            Action::Restore(id) => {
                self.status = match quarantine::restore(self.home, &id) {
                    Ok(o) if o.failed.is_empty() => format!("Restored {} paths. Press R to rescan.", o.done),
                    Ok(o) => format!("Restored {} paths, {} failed (in use?).", o.done, o.failed.len()),
                    Err(e) => format!("Restore failed: {e}"),
                };
                self.batches = quarantine::list(self.home);
                Self::move_sel(&mut self.q_state, self.batches.len(), 0);
            }
        }
    }
}

// ---------- drawing ----------

fn safety_style(s: Safety) -> Style {
    match s {
        Safety::Safe => Style::new().fg(Color::Green),
        Safety::Redownload => Style::new().fg(Color::Yellow),
        Safety::Manual => Style::new().fg(Color::Blue),
    }
}

fn short(p: &str) -> String {
    if let Some(h) = paths::home() {
        let hs = h.to_string_lossy();
        if paths::is_within_or_eq(Path::new(p), &h) {
            if let Some(rest) = p.get(hs.len()..) {
                return format!("~{rest}");
            }
        }
    }
    p.to_string()
}

fn local(t: chrono::DateTime<chrono::Utc>) -> String {
    t.with_timezone(&chrono::Local).format("%a %d %b %H:%M").to_string()
}

fn draw(f: &mut Frame, app: &mut App) {
    let [top, body, foot] =
        Layout::vertical([Constraint::Length(1), Constraint::Min(0), Constraint::Length(2)]).areas(f.area());
    let idx = match app.tab {
        Tab::Grew => 0,
        Tab::Clean => 1,
        Tab::Quarantine => 2,
    };
    let [tabs_area, summary_area] = Layout::horizontal([Constraint::Min(40), Constraint::Length(48)]).areas(top);
    f.render_widget(
        Tabs::new(vec![" 1 What grew ", " 2 Clean ", " 3 Quarantine "])
            .select(idx)
            .highlight_style(Style::new().fg(Color::Black).bg(Color::Cyan).bold())
            .divider(""),
        tabs_area,
    );
    let cleanable: u64 = app.found.iter().filter(|f| f.rule.safety != Safety::Manual).map(|f| f.bytes()).sum();
    let held: u64 = app.batches.iter().map(|b| b.stored_bytes()).sum();
    let summary = if app.running(Job::Scan) && app.found.is_empty() {
        format!("scanning caches...   quarantined {} ", fmt::bytes(held))
    } else {
        format!("cleanable {}   quarantined {} ", fmt::bytes(cleanable), fmt::bytes(held))
    };
    f.render_widget(
        Paragraph::new(summary)
            .alignment(Alignment::Right)
            .dim(),
        summary_area,
    );

    match app.tab {
        Tab::Grew => draw_grew(f, app, body),
        Tab::Clean => draw_clean(f, app, body),
        Tab::Quarantine => draw_quarantine(f, app, body),
    }

    let keys = match app.tab {
        Tab::Grew => "↑↓ move  [ ] compare older/newer  w recent writes/compare  Enter clean this  s snapshot now  Tab next  q quit",
        Tab::Clean => "↑↓ move  →/← open/close  Space select  a suggestions  x clear  c quarantine  D delete now  R rescan  q quit",
        Tab::Quarantine => "↑↓ move  r restore  p purge (free space)  q quit",
    };
    f.render_widget(
        Paragraph::new(vec![status_line(app), Line::from(keys).dim()]),
        foot,
    );

    if let Some(m) = &app.modal {
        draw_modal(f, app, m);
    }
}

fn status_line(app: &App) -> Line<'static> {
    if app.jobs.is_empty() {
        return Line::from(app.status.clone()).yellow();
    }
    const SPIN: [&str; 8] = ["⠋", "⠙", "⠹", "⠸", "⠼", "⠴", "⠦", "⠧"];
    let parts: Vec<String> = app
        .jobs
        .iter()
        .map(|(j, t0)| {
            let what = match j {
                Job::Scan => "scanning caches and projects",
                Job::Snapshot => "measuring folders for a snapshot",
            };
            format!("{what} {}s", t0.elapsed().as_secs())
        })
        .collect();
    Line::from(format!("{} {}   (keep browsing, results appear when ready)", SPIN[app.tick % SPIN.len()], parts.join(", ")))
        .cyan()
}

fn draw_grew(f: &mut Frame, app: &mut App, area: Rect) {
    let Some(d) = &app.diff else {
        let msg = match app.snaps.len() {
            0 if app.running(Job::Snapshot) => {
                "Measuring your folders for the first snapshot (about 20 s per 100 GB).\n\nThe moment it finishes, this tab shows the files created in the last 7 days.\nMeanwhile, tab 2 fills in with caches you can clean.".to_string()
            }
            0 => "No snapshots yet. Press s to measure your folders.".to_string(),
            _ => format!(
                "One snapshot so far ({}).\n\nwhatgrew shows what grew between two snapshots. Press s later to take another,\nor run `whatgrew schedule` once so Windows takes one every day.\n\nMeanwhile, tab 2 lists caches you can clean right now.",
                local(app.snaps[0].taken_at)
            ),
        };
        f.render_widget(Paragraph::new(msg).block(Block::bordered().title(" What grew ")).wrap(Wrap { trim: false }), area);
        return;
    };
    let [head, table_area] = Layout::vertical([Constraint::Length(2), Constraint::Min(0)]).areas(area);
    let mut spans = vec![
        Span::styled(if d.recent { " New files " } else { " Changed " }, Style::new().bold()),
        Span::raw(format!("{} → {} ", local(d.from), local(d.to))),
        Span::raw(format!("({})   ", fmt::span((d.to - d.from).num_seconds() as f64 / 86400.0))).dim(),
    ];
    for r in &d.roots {
        let st = if r.delta > 0 { Style::new().red() } else { Style::new().green() };
        spans.push(Span::raw(format!("{} ", short(&r.path))));
        spans.push(Span::styled(format!("{}  ", fmt::signed(r.delta)), st.bold()));
    }
    f.render_widget(
        Paragraph::new(vec![
            Line::from(spans),
            if d.recent {
                Line::from(if app.snaps.len() < 2 {
                    " From creation dates in one snapshot: deletions and in-place growth do not show. Press s tomorrow for a true comparison."
                } else {
                    " From creation dates in the newest snapshot. Press w to compare snapshots instead."
                })
                .dim()
            } else {
                Line::from(format!(
                    " snapshot {} of {}, [ and ] pick another to compare with, w shows recent writes",
                    app.base + 1,
                    app.snaps.len()
                ))
                .dim()
            },
        ]),
        head,
    );
    let max = d.changes.iter().map(|c| c.delta.unsigned_abs()).max().unwrap_or(1).max(1);
    let rows: Vec<Row> = d
        .changes
        .iter()
        .map(|c| {
            let st = if c.delta > 0 { Style::new().red() } else { Style::new().green() };
            let n = ((c.delta.unsigned_abs() as f64 / max as f64) * 12.0).ceil() as usize;
            let tag = match c.kind {
                diff::ChangeKind::New => "  new",
                diff::ChangeKind::Gone => "  gone",
                diff::ChangeKind::Elsewhere => "  spread inside",
                diff::ChangeKind::Folder => "",
            };
            let rule = rules::rule_for(Path::new(&c.path), &app.rule_roots);
            let rule_cell = match rule {
                Some(r) => Cell::from(r.id).style(safety_style(r.safety)),
                None => Cell::from(if c.path.to_lowercase().contains("whatgrew") { "quarantine" } else { "" }).dim(),
            };
            Row::new(vec![
                Cell::from(fmt::signed(c.delta)).style(st.bold()),
                Cell::from("█".repeat(n)).style(st),
                Cell::from(fmt::bytes(c.now)).dim(),
                Cell::from(Line::from(vec![Span::raw(short(&c.path)), Span::raw(tag).dim()])),
                rule_cell,
            ])
        })
        .collect();
    let empty = rows.is_empty();
    let table = Table::new(
        rows,
        [Constraint::Length(11), Constraint::Length(13), Constraint::Length(9), Constraint::Min(30), Constraint::Length(12)],
    )
    .header(Row::new(vec!["change", "", "now", "folder", "rule"]).bold())
    .row_highlight_style(Style::new().bg(Color::DarkGray))
    .block(Block::bordered().title(if empty { " Nothing changed by more than 50 MB " } else { " What grew " }));
    f.render_stateful_widget(table, table_area, &mut app.grew_state);
}

fn draw_clean(f: &mut Frame, app: &mut App, area: Rect) {
    let [left, right] = Layout::horizontal([Constraint::Percentage(64), Constraint::Percentage(36)]).areas(area);
    let rows: Vec<Row> = app
        .rows
        .iter()
        .map(|r| match *r {
            RowRef::Rule(ri) => {
                let fd = &app.found[ri];
                let sel = (0..fd.items.len()).filter(|i| app.selected.contains(&(ri, *i))).count();
                let mark = if fd.rule.safety == Safety::Manual {
                    "   ".to_string()
                } else if sel == 0 {
                    "[ ]".into()
                } else if sel == fd.items.iter().filter(|i| i.cleanable).count() {
                    "[x]".into()
                } else {
                    "[-]".into()
                };
                let arrow = if app.expanded.contains(&ri) { "▾" } else { "▸" };
                Row::new(vec![
                    Cell::from(mark),
                    Cell::from(format!("{arrow} {}", fd.rule.name)).bold(),
                    Cell::from(fmt::bytes(fd.bytes())).bold(),
                    Cell::from(fd.rule.safety.label()).style(safety_style(fd.rule.safety)),
                    Cell::from(format!("{} items", fd.items.len())).dim(),
                ])
            }
            RowRef::Item(ri, ii) => {
                let it = &app.found[ri].items[ii];
                let mark = if !it.cleanable {
                    "   "
                } else if app.selected.contains(&(ri, ii)) {
                    " x "
                } else {
                    " · "
                };
                let mut name = vec![Span::raw(format!("    {}", short(&it.label)))];
                if let Some(n) = &it.note {
                    name.push(Span::raw(format!("  {n}")).magenta());
                }
                Row::new(vec![
                    Cell::from(mark),
                    Cell::from(Line::from(name)),
                    Cell::from(fmt::bytes(it.bytes)),
                    Cell::from(if it.suggested { "suggested" } else { "" }).green(),
                    Cell::from(fmt::ago(it.newest)).dim(),
                ])
            }
        })
        .collect();
    let n_sel = app.selected.len();
    let title = if n_sel == 0 {
        " Caches  (nothing selected) ".to_string()
    } else {
        format!(" Caches  ({n_sel} selected, {}) ", fmt::bytes(app.picked_bytes()))
    };
    let table = Table::new(
        rows,
        [Constraint::Length(3), Constraint::Min(30), Constraint::Length(9), Constraint::Length(11), Constraint::Length(11)],
    )
    .header(Row::new(vec!["", "what", "size", "safety", "changed"]).bold())
    .row_highlight_style(Style::new().bg(Color::DarkGray))
    .block(Block::bordered().title(title));
    f.render_stateful_widget(table, left, &mut app.clean_state);

    // Detail panel.
    let cur = app.clean_state.selected().and_then(|i| app.rows.get(i).copied());
    let mut lines: Vec<Line> = vec![];
    if let Some(RowRef::Rule(ri) | RowRef::Item(ri, _)) = cur {
        let fd = &app.found[ri];
        let r = fd.rule;
        lines.push(Line::from(r.name).bold());
        lines.push(Line::from(vec![
            Span::styled(r.safety.label(), safety_style(r.safety).bold()),
            Span::raw(format!("  ·  {}", r.group)).dim(),
        ]));
        lines.push(Line::from(""));
        lines.push(Line::from(r.about));
        lines.push(Line::from(""));
        let meaning = match r.safety {
            Safety::Safe => "The tool recreates this by itself.",
            Safety::Redownload => "Comes back on next use, but may take a long download or rebuild.",
            Safety::Manual => "whatgrew only measures this. Use the command below.",
        };
        lines.push(Line::from(meaning).italic());
        if !r.commands.is_empty() {
            lines.push(Line::from(""));
            lines.push(Line::from("Commands:").bold());
            for c in r.commands {
                lines.push(Line::from(format!("  {c}")).cyan());
            }
        }
        lines.push(Line::from(""));
        if let Some(RowRef::Item(_, ii)) = cur {
            let it = &fd.items[ii];
            lines.push(Line::from(format!("{}  ·  {} files  ·  changed {}", fmt::bytes(it.bytes), it.files, fmt::ago(it.newest))));
            if let Some(n) = &it.note {
                lines.push(Line::from(n.clone()).magenta());
            }
            for p in it.paths.iter().take(4) {
                lines.push(Line::from(short(&p.to_string_lossy())).dim());
            }
            if it.paths.len() > 4 {
                lines.push(Line::from(format!("...and {} more", it.paths.len() - 4)).dim());
            }
        } else {
            lines.push(Line::from("Found at:").bold());
            for p in fd.roots.iter().take(6) {
                lines.push(Line::from(short(&p.to_string_lossy())).dim());
            }
        }
    }
    f.render_widget(Paragraph::new(lines).wrap(Wrap { trim: false }).block(Block::bordered().title(" Details ")), right);
}

fn draw_quarantine(f: &mut Frame, app: &mut App, area: Rect) {
    let [left, right] = Layout::horizontal([Constraint::Percentage(45), Constraint::Percentage(55)]).areas(area);
    let rows: Vec<Row> = app
        .batches
        .iter()
        .map(|b| {
            let age = (chrono::Utc::now() - b.created).num_seconds() as f64 / 86400.0;
            Row::new(vec![
                Cell::from(b.id.clone()),
                Cell::from(format!("{} ago", fmt::span(age))).dim(),
                Cell::from(format!("{}", b.stored_count())),
                Cell::from(fmt::bytes(b.stored_bytes())).bold(),
            ])
        })
        .collect();
    let title = if app.batches.is_empty() { " Quarantine is empty " } else { " Quarantine batches " };
    let table = Table::new(rows, [Constraint::Length(18), Constraint::Length(10), Constraint::Length(6), Constraint::Min(9)])
        .header(Row::new(vec!["batch", "age", "items", "size"]).bold())
        .row_highlight_style(Style::new().bg(Color::DarkGray))
        .block(Block::bordered().title(title));
    f.render_stateful_widget(table, left, &mut app.q_state);

    let mut lines: Vec<Line> = vec![
        Line::from("Cleaned items wait here so you can undo. Space is freed when a batch is purged.").italic(),
        Line::from(""),
    ];
    if let Some(b) = app.q_state.selected().and_then(|i| app.batches.get(i)) {
        for e in b.entries.iter().filter(|e| e.state == quarantine::State::Stored) {
            lines.push(Line::from(vec![
                Span::raw(format!("{:>9}  ", fmt::bytes(e.bytes))),
                Span::styled(format!("[{}] ", e.rule), Style::new().cyan()),
                Span::raw(short(&e.original.to_string_lossy())),
            ]));
        }
    }
    f.render_widget(Paragraph::new(lines).wrap(Wrap { trim: false }).block(Block::bordered().title(" Contents ")), right);
}

fn centered(area: Rect, w: u16, h: u16) -> Rect {
    let w = w.min(area.width);
    let h = h.min(area.height);
    Rect { x: area.x + (area.width - w) / 2, y: area.y + (area.height - h) / 2, width: w, height: h }
}

fn draw_modal(f: &mut Frame, app: &App, m: &Modal) {
    let (title, body, danger) = match m {
        Modal::Clean { permanent: false } => (
            " Move to quarantine ",
            format!(
                "Move {} items ({}) to quarantine?\n\nThey leave their folders now and can be restored from tab 3.\nThe space is freed when you purge the batch there.",
                app.selected.len(),
                fmt::bytes(app.picked_bytes())
            ),
            false,
        ),
        Modal::Clean { permanent: true } => (
            " Delete now ",
            format!(
                "Delete {} items ({}) permanently?\n\nThis frees the space immediately and cannot be undone.",
                app.selected.len(),
                fmt::bytes(app.picked_bytes())
            ),
            true,
        ),
        Modal::Purge(id) => (
            " Purge batch ",
            format!("Delete quarantine batch {id} for good?\n\nThis frees its space and cannot be undone."),
            true,
        ),
        Modal::Restore(id) => (" Restore batch ", format!("Put everything in batch {id} back where it came from?"), false),
    };
    let area = centered(f.area(), 70, 9);
    f.render_widget(Clear, area);
    let border = if danger { Style::new().red() } else { Style::new().cyan() };
    let mut text = Text::from(body);
    text.push_line(Line::from(""));
    text.push_line(Line::from("y / Enter: yes      any other key: cancel").bold());
    f.render_widget(
        Paragraph::new(text).wrap(Wrap { trim: false }).block(Block::bordered().title(title).border_style(border)),
        area,
    );
}

#[cfg(test)]
mod tests {
    use super::*;
    use ratatui::backend::TestBackend;
    use std::fs;

    fn screen(term: &Terminal<TestBackend>) -> String {
        let b = term.backend().buffer();
        (0..b.area.height)
            .map(|y| (0..b.area.width).map(|x| b[(x, y)].symbol()).collect::<String>())
            .collect::<Vec<_>>()
            .join("\n")
    }

    /// Drive the UI with keys on a fake cache: select, quarantine, see it in tab 3, restore.
    #[test]
    fn select_clean_and_restore_through_the_ui() {
        let home = tempfile::tempdir().unwrap();
        let parent = tempfile::tempdir().unwrap();
        let root = parent.path().join("cache");
        fs::create_dir_all(root.join("model-a")).unwrap();
        fs::write(root.join("model-a/w.bin"), vec![0u8; 4096]).unwrap();
        let item = rules::Item {
            label: "model-a".into(),
            root: root.clone(),
            paths: vec![root.join("model-a")],
            bytes: 4096,
            files: 1,
            newest: None,
            cleanable: true,
            note: None,
            suggested: false,
        };
        let cfg = Config::default();
        let mut app = App::new(home.path(), &cfg);
        app.tab = Tab::Clean;
        app.found = vec![Found { rule: &rules::PROJECTS, roots: vec![root.clone()], items: vec![item] }];
        app.rebuild_rows();
        let mut term = Terminal::new(TestBackend::new(140, 30)).unwrap();

        app.key(KeyCode::Right); // expand the rule
        assert_eq!(app.rows.len(), 2);
        app.key(KeyCode::Down);
        app.key(KeyCode::Char(' ')); // select the item
        assert_eq!(app.selected.len(), 1);
        term.draw(|f| draw(f, &mut app)).unwrap();
        assert!(screen(&term).contains("1 selected"));

        app.key(KeyCode::Char('c'));
        term.draw(|f| draw(f, &mut app)).unwrap();
        assert!(screen(&term).contains("Move 1 items"), "confirm dialog shown");
        app.key(KeyCode::Char('y'));
        let a = app.pending.take().unwrap();
        app.perform(a);
        assert!(!root.join("model-a").exists(), "moved to quarantine");
        assert_eq!(app.batches.len(), 1);

        app.key(KeyCode::Char('3'));
        term.draw(|f| draw(f, &mut app)).unwrap();
        assert!(screen(&term).contains("[projects]"));
        app.key(KeyCode::Char('r'));
        app.key(KeyCode::Enter);
        let a = app.pending.take().unwrap();
        app.perform(a);
        assert!(root.join("model-a/w.bin").exists(), "restored");

        app.key(KeyCode::Char('1'));
        term.draw(|f| draw(f, &mut app)).unwrap();
        assert!(screen(&term).contains("No snapshots yet"));
        app.key(KeyCode::Char('q'));
        assert!(app.quit);
    }

    /// A background snapshot finishes, the first-run view switches to recent writes,
    /// and `a` selects only suggested items.
    #[test]
    fn background_snapshot_then_recent_view_and_suggestions() {
        let home = tempfile::tempdir().unwrap();
        let data = tempfile::tempdir().unwrap();
        let big = data.path().join("models").join("fresh");
        fs::create_dir_all(&big).unwrap();
        let f = fs::File::create(big.join("w.bin")).unwrap();
        f.set_len(60 * 1024 * 1024).unwrap(); // 60 MB written "today"
        drop(f);
        let cfg = Config { roots: vec![data.path().to_path_buf()], min_mb: 1, ..Config::default() };
        let mut app = App::new(home.path(), &cfg);
        app.load_snaps(true);
        app.spawn(Job::Snapshot);
        assert!(app.running(Job::Snapshot));
        let t0 = Instant::now();
        while app.running(Job::Snapshot) && t0.elapsed() < Duration::from_secs(30) {
            std::thread::sleep(Duration::from_millis(20));
            app.collect_jobs();
        }
        assert!(!app.running(Job::Snapshot), "job finished");
        let d = app.diff.as_ref().expect("recent view from the first snapshot");
        assert!(d.recent);
        assert!(d.changes.iter().any(|c| c.path.ends_with("fresh")), "{:?}", d.changes);
        let mut term = Terminal::new(TestBackend::new(140, 20)).unwrap();
        term.draw(|f| draw(f, &mut app)).unwrap();
        assert!(screen(&term).contains("New files"));

        let mk = |n: &str, s: bool| rules::Item {
            label: n.into(),
            root: data.path().to_path_buf(),
            paths: vec![data.path().join(n)],
            bytes: 1,
            files: 1,
            newest: None,
            cleanable: true,
            note: None,
            suggested: s,
        };
        app.found = vec![Found { rule: &rules::PROJECTS, roots: vec![], items: vec![mk("keep", false), mk("old", true)] }];
        app.rebuild_rows();
        app.tab = Tab::Clean;
        app.key(KeyCode::Char('a'));
        assert_eq!(app.selected.iter().copied().collect::<Vec<_>>(), vec![(0, 1)]);
    }
}