//! native-tui (also `native` with no command): a browser in SPM's layout. A filtered list on
//! the left, the highlighted package on the right, views for installing,
//! removing, updates, orphans and history. Changes run the same commands
//! the CLI does, outside the TUI, so their output is the usual one.

use native_core::config::{Config, in_root};
use native_core::db::{Db, HistoryRow};
use native_core::graph::Graph;
use native_core::pkginfo::Package;
use native_core::syncdb::SyncPkg;
use anyhow::Result;
use clap::Parser;
use crossterm::event::{self, Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers, MouseButton, MouseEvent, MouseEventKind};
use ratatui::layout::{Constraint, Layout, Position, Rect};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span, Text};
use ratatui::widgets::{Block, BorderType, Clear, List, ListItem, ListState, Paragraph, Wrap};
use std::collections::{BTreeMap, BTreeSet, HashMap};

mod apps;
mod source;

const FROST: Color = Color::Rgb(0x88, 0xc0, 0xd0);
const BLUE: Color = Color::Rgb(0x81, 0xa1, 0xc1);
const GREEN: Color = Color::Rgb(0xa3, 0xbe, 0x8c);
const YELLOW: Color = Color::Rgb(0xeb, 0xcb, 0x8b);
const ORANGE: Color = Color::Rgb(0xd0, 0x87, 0x70);
const RED: Color = Color::Rgb(0xbf, 0x61, 0x6a);
const PURPLE: Color = Color::Rgb(0xb4, 0x8e, 0xad);
const DIM: Color = Color::Rgb(0xa0, 0xaa, 0xbe);
const SNOW: Color = Color::Rgb(0xd8, 0xde, 0xe9);
const WHITE: Color = Color::Rgb(0xec, 0xef, 0xf4);
const BORDER: Color = Color::Rgb(0x61, 0x6e, 0x88);
const SELECT: Color = Color::Rgb(0x4c, 0x56, 0x6a);

#[derive(Parser)]
#[command(name = "native-tui", version, about = "Browse, install, remove and downgrade packages with native")]
struct Cli {
    /// The view to open: install, remove, update, downgrade, orphans, history or sandboxed
    view: Option<String>,
    /// A search to start with; with downgrade, a package goes straight to its versions
    query: Vec<String>,
    #[arg(long, env = "NATIVE_DB", default_value = "/var/lib/native/native.db")]
    db: std::path::PathBuf,
    #[arg(long, default_value = "/")]
    root: std::path::PathBuf,
    #[arg(long, default_value = "/etc/native.toml")]
    config: std::path::PathBuf,
}

fn main() {
    let mut cli = Cli::parse();
    cli.db = in_root(&cli.root, &cli.db);
    let start = match cli.view.as_deref().map(|v| (v, View::named(v))) {
        None => None,
        Some((_, Some(v))) => Some(v),
        Some((v, None)) => {
            eprintln!("native-tui: no view called {v}: install, remove, update, downgrade, orphans, history or sandboxed");
            std::process::exit(2);
        }
    };
    let query = cli.query.join(" ");
    if let Err(e) = run(&cli, start, &query) {
        eprintln!("native-tui: {e:#}");
        std::process::exit(1);
    }
}

#[derive(Clone, Copy, PartialEq)]
enum View {
    Install,
    Remove,
    Updates,
    Downgrade,
    Orphans,
    History,
    Apps,
}

const VIEWS: [View; 7] = [View::Install, View::Remove, View::Updates, View::Downgrade, View::Orphans, View::History, View::Apps];

impl View {
    /// The view a name on the command line means: its tab name or SPM's word for it.
    fn named(s: &str) -> Option<View> {
        Some(match s.to_lowercase().as_str() {
            "install" | "i" => View::Install,
            "remove" | "r" => View::Remove,
            "update" | "updates" | "u" => View::Updates,
            "downgrade" | "d" => View::Downgrade,
            "orphan" | "orphans" | "o" => View::Orphans,
            "history" | "h" => View::History,
            "sandboxed" | "sandbox" | "apps" | "s" => View::Apps,
            _ => return None,
        })
    }

    /// The tab, as SPM's menu names it.
    fn title(self) -> &'static str {
        match self {
            View::Install => "Install",
            View::Remove => "Remove",
            View::Updates => "Update",
            View::Downgrade => "Downgrade",
            View::Orphans => "Orphans",
            View::History => "History",
            View::Apps => "Sandboxed",
        }
    }

    fn heading(self) -> &'static str {
        match self {
            View::Install => "Install Packages",
            View::Remove => "Remove Packages",
            View::Updates => "Update Packages",
            View::Downgrade => "Downgrade Packages",
            View::Orphans => "Clean Orphans",
            View::History => "History",
            View::Apps => "Sandboxed",
        }
    }

    fn hint(self) -> &'static str {
        match self {
            View::Install => "Tab mark · Enter install · Ctrl+S sandbox · Ctrl+B prebuilt · Ctrl+N note",
            View::Remove => "Tab mark · Enter remove · Ctrl+S sandbox · Ctrl+B prebuilt · Ctrl+E explicit/dependency · Ctrl+N note",
            View::Updates => "Enter update everything",
            View::Downgrade => "Enter pick a version",
            View::Orphans => "Tab mark · Enter remove",
            View::History => "Ctrl+Z undo the last change",
            View::Apps => "Enter permissions or sandbox it · Ctrl+O open · Ctrl+D unsandbox · Del delete",
        }
    }
}

/// One row of the list, whatever the view.
struct Row {
    name: String,
    version: String,
    /// Upgrade target, history action, or repo; shown after the version.
    extra: String,
    extra_color: Color,
    installed: bool,
    desc: String,
}

struct Data {
    db: Db,
    cfg: Config,
    installed: Vec<Package>,
    repo: Vec<SyncPkg>,
    /// The repo package each name would install from.
    winner: HashMap<String, usize>,
    notes: BTreeMap<String, String>,
    history: Vec<HistoryRow>,
    updates: Vec<(String, String, String)>,
    cache: u64,
    /// Cached versions older than the installed one, newest first.
    older: BTreeMap<String, Vec<String>>,
    /// What each name installs as now: the lists from the last update.
    /// `repo` is the newest lists, which `native refresh` may have moved past these.
    installable: HashMap<String, String>,
    checked: Option<std::time::SystemTime>,
    /// Installed packages no repo has: nothing updates them.
    foreign: BTreeSet<String>,
    /// AUR packages no repo has, by name.
    aur: BTreeMap<String, native_core::aur::AurPkg>,
    /// Sandboxed apps and the ones native has settings for.
    apps: Vec<apps::Info>,
}

impl Data {
    fn load(cli: &Cli) -> Result<Data> {
        let cfg = Config::load_in(&cli.root, &cli.config)?;
        let db = Db::open(&cli.db)?;
        let installed = db.packages()?;
        let ((repo, installable), index, cache, mut aur, apps) = std::thread::scope(|s| {
            let repos = s.spawn(|| {
                let (newest, installable) = native_core::fetch::newest_and_installable(&cfg, &cli.root);
                (newest.map(|(r, _)| r).unwrap_or_default(), installable.unwrap_or_default())
            });
            let index = s.spawn(|| native_core::fetch::cache_index(&cfg, &cli.root));
            let cache = s.spawn(|| std::fs::read_dir(in_root(&cli.root, &cfg.cache_dir)).map(|rd| rd.flatten().filter_map(|e| e.metadata().ok()).map(|m| m.len()).sum()).unwrap_or(0u64));
            let aur = s.spawn(|| if cfg.aur { native_core::aur::load(&cfg, &cli.root).into_iter().map(|a| (a.name.clone(), a)).collect() } else { BTreeMap::new() });
            let apps = s.spawn(|| apps::load(&cfg));
            (repos.join().unwrap_or_default(), index.join().unwrap_or_default(), cache.join().unwrap_or(0), aur.join().unwrap_or_default(), apps.join().unwrap_or_default())
        });
        let mut winner = HashMap::new();
        for (i, sp) in repo.iter().enumerate() {
            winner.entry(sp.pkg.name.clone()).or_insert(i);
        }
        let mut hold = cfg.hold.clone();
        hold.extend(db.holds()?.into_keys());
        let updates = native_core::resolve::update(&installed, &native_core::resolve::update_repo(&cfg, &installed, &repo), &hold)
            .map(|plan| plan.install.iter().map(|i| (i.sp.pkg.name.clone(), i.old.clone().unwrap_or_default(), i.sp.pkg.version.clone())).collect())
            .unwrap_or_default();
        let mut older: BTreeMap<String, Vec<String>> = BTreeMap::new();
        {
            let have: HashMap<&str, &str> = installed.iter().map(|p| (p.name.as_str(), p.version.as_str())).collect();
            for c in index {
                if let Some(cur) = have.get(c.name.as_str())
                    && native_core::version::vercmp(&c.version, cur).is_lt()
                {
                    older.entry(c.name).or_default().push(c.version);
                }
            }
            for v in older.values_mut() {
                v.sort_by(|a, b| native_core::version::vercmp(b, a));
                v.dedup();
            }
        }
        aur.retain(|name, _| !winner.contains_key(name));
        let foreign = installed.iter().filter(|p| !winner.contains_key(&p.name)).map(|p| p.name.clone()).collect();
        Ok(Data {
            foreign,
            aur,
            apps,
            checked: native_core::fetch::last_checked(&cfg, &cli.root),
            notes: db.notes()?,
            history: db.history(None, 500)?,
            cfg,
            installed,
            repo,
            winner,
            updates,
            cache,
            older,
            installable,
            db,
        })
    }

    /// Newer in the repos than what an install would take now.
    fn is_new(&self, name: &str) -> bool {
        self.winner.get(name).is_some_and(|&i| self.installable.get(name) != Some(&self.repo[i].pkg.version))
    }
}

struct App {
    view: View,
    query: String,
    rows: Vec<Row>,
    /// Indexes into rows that match the query, best first.
    shown: Vec<usize>,
    state: ListState,
    marked: BTreeSet<String>,
    /// Not installed yet, flagged with Ctrl+B: Enter installs them as the distro's binaries.
    prebuilt: BTreeSet<String>,
    preview_pct: u16,
    preview_scroll: u16,
    /// Rows the list showed last frame: a page for PgUp/PgDn.
    page: usize,
    /// Downgrade: the package whose cached versions the list shows.
    versions_of: Option<String>,
    /// Where things were drawn last frame, for the mouse.
    hit: Hit,
    last_click: Option<(std::time::Instant, usize)>,
    /// The removal menu, when open: the highlighted choice and the packages.
    menu: Option<(usize, Vec<String>)>,
    /// The box asking before Ctrl+E, when open: each package and whether it's explicit now.
    mark: Option<Vec<(String, bool)>>,
    /// The note being written, when the box is open: the package and the text.
    note: Option<(String, String)>,
    /// The first row on screen.
    top: usize,
    /// The source viewer, when open: it takes the whole screen.
    source: Option<source::Source>,
    /// The keys popup, when open: how far it's scrolled.
    help: Option<u16>,
    /// The furthest the keys popup scrolled last frame.
    help_max: u16,
    /// The permissions box over an app, when open.
    perms: Option<apps::Perms>,
    /// The box asking before sandboxing a package, when open.
    confirm: Option<apps::Confirm>,
    /// An app just sandboxed with plain settings: its permissions box opens next.
    then_perms: Option<String>,
    /// The lit button of the box that's open.
    focus: usize,
    /// What the footer says in place of the keys until the next key: the text, and whether it's an error.
    status: Option<(String, bool)>,
}

/// The keys every view has, as the footer lists them.
const KEYS: [(&str, &str); 8] = [
    ("?", "all keys"),
    ("type", "to filter"),
    ("←/→", "views"),
    ("Shift+↑↓/PgUp/PgDn", "details"),
    ("Alt+[ ]", "width"),
    ("Ctrl+P", "source"),
    ("Ctrl+R", "look for updates"),
    ("Esc", "quit"),
];

/// One row of the keys popup.
enum HelpRow {
    Section(String),
    Key(String, String),
    Text(String),
}

fn help_rows() -> Vec<HelpRow> {
    let key = |k: &str, d: &str| HelpRow::Key(k.into(), d.into());
    let mut rows = vec![HelpRow::Section("Everywhere".into())];
    rows.extend(KEYS.iter().map(|(k, d)| key(k, d)));
    rows.extend([
        key("↑↓", "move in the list"),
        key("PgUp/PgDn", "a page up or down"),
        key("Home/End", "the first or last row"),
        key("Backspace", "the filter's last letter"),
        key("Ctrl+U", "clear the filter"),
        key("Ctrl+C", "quit"),
        HelpRow::Text("Esc first clears the filter and the marks, and in a package's versions goes back; with nothing left to clear it quits.".into()),
        HelpRow::Text("The mouse wheel scrolls what it's over, a click picks a row or a tab, a second click acts on it, a right click marks it.".into()),
    ]);
    for v in VIEWS {
        rows.push(HelpRow::Section(v.heading().into()));
        rows.extend(v.hint().split(" · ").filter_map(|p| p.split_once(' ')).map(|(k, d)| key(k, d)));
        if v == View::Downgrade {
            rows.push(HelpRow::Text("In a package's versions: Enter downgrade to it · Esc back".into()));
        }
    }
    rows
}

/// Word-wrap `text` to `width` columns; a word longer than that is split.
fn wrap(text: &str, width: usize) -> Vec<String> {
    let width = width.max(1);
    let mut lines = vec![];
    let mut cur = String::new();
    for word in text.split(' ') {
        let n = cur.chars().count();
        if n > 0 && n + 1 + word.chars().count() > width {
            lines.push(std::mem::take(&mut cur));
        }
        if !cur.is_empty() {
            cur.push(' ');
        }
        cur.push_str(word);
        while cur.chars().count() > width {
            let head: String = cur.chars().take(width).collect();
            cur = cur.chars().skip(width).collect();
            lines.push(head);
        }
    }
    if !cur.is_empty() || lines.is_empty() {
        lines.push(cur);
    }
    lines
}

/// The keys popup, sized to its table. Returns how far it can scroll.
fn help(f: &mut ratatui::Frame, area: Rect, rows: &[HelpRow], scroll: u16) -> u16 {
    let len = |s: &String| s.chars().count();
    let key_w = rows.iter().filter_map(|r| if let HelpRow::Key(k, _) = r { Some(len(k)) } else { None }).max().unwrap_or(8).min(20);
    let longest = rows.iter().filter_map(|r| if let HelpRow::Key(_, d) = r { Some(len(d)) } else { None }).max().unwrap_or(30);
    let room = (area.width as usize).saturating_sub(10);
    let desc_w = longest.max(40).min(60).min(room.saturating_sub(key_w + 3)).max(10);
    let title = " Keys ";
    let pw = ((key_w + 3 + desc_w + 6) as u16).max(title.len() as u16 + 8).min(area.width);
    let w = (pw as usize).saturating_sub(6);
    // Each section's description column is only as wide as its longest entry.
    let mut sec_w = vec![0; rows.len()];
    let mut start = 0;
    for i in 0..=rows.len() {
        if i == rows.len() || matches!(rows[i], HelpRow::Section(_)) {
            let m = rows[start..i].iter().filter_map(|r| if let HelpRow::Key(_, d) = r { Some(len(d)) } else { None }).max().unwrap_or(0);
            sec_w[start..i].fill(m.min(w.saturating_sub(key_w + 3)).max(1));
            start = i;
        }
    }
    let mut lines: Vec<Line> = vec![];
    for (ri, r) in rows.iter().enumerate() {
        match r {
            HelpRow::Section(s) => {
                if !lines.is_empty() {
                    lines.push(Line::raw(""));
                }
                let rule = w.saturating_sub(len(s) + 1);
                lines.push(Line::from(vec![Span::styled(format!("{s} "), Style::new().fg(FROST)), Span::styled("─".repeat(rule), Style::new().fg(BORDER))]));
            }
            HelpRow::Key(k, d) => {
                let dw = sec_w[ri];
                for (i, part) in wrap(d, dw).into_iter().enumerate() {
                    let k = if i == 0 { k.chars().take(key_w).collect() } else { String::new() };
                    lines.push(Line::from(vec![Span::styled(format!(" {k:<key_w$}  "), Style::new().fg(FROST)), Span::styled(part, Style::new().fg(SNOW))]));
                }
            }
            HelpRow::Text(t) => {
                for part in wrap(t, w.saturating_sub(1)) {
                    lines.push(Line::styled(format!(" {part}"), Style::new().fg(DIM)));
                }
            }
        }
    }
    let ph = (lines.len() as u16 + 4).min(area.height.saturating_sub(2).max(area.height.min(6)));
    let r = Rect::new(area.x + (area.width - pw) / 2, area.y + area.height.saturating_sub(ph) / 2, pw, ph);
    let b = Block::bordered().border_type(BorderType::Rounded).border_style(Style::new().fg(BORDER)).title(Span::styled(title, Style::new().fg(FROST).add_modifier(Modifier::BOLD)));
    let inner = b.inner(r);
    f.render_widget(Clear, r);
    f.render_widget(b, r);
    let body = Rect::new(inner.x + 2, inner.y + 1, inner.width.saturating_sub(4), inner.height.saturating_sub(2));
    let max = (lines.len() as u16).saturating_sub(body.height);
    let scroll = scroll.min(max);
    f.render_widget(Paragraph::new(lines).scroll((scroll, 0)), body);
    let pos = if max == 0 { String::new() } else { format!("{}% · ", scroll as usize * 100 / max as usize) };
    let foot = format!(" {pos}j/k scroll · Esc close ");
    let fw = (foot.chars().count() as u16).min(r.width.saturating_sub(4));
    f.render_widget(Span::styled(foot, Style::new().fg(DIM)), Rect::new(r.right().saturating_sub(fw + 2), r.bottom().saturating_sub(1), fw, 1));
    max
}

fn help_key(app: &mut App, code: KeyCode) {
    let Some(s) = app.help else { return };
    app.help = match code {
        KeyCode::Esc | KeyCode::F(1) | KeyCode::Char('q' | '?') => None,
        KeyCode::Down | KeyCode::Char('j') => Some(s.saturating_add(1)),
        KeyCode::Up | KeyCode::Char('k') => Some(s.saturating_sub(1)),
        KeyCode::PageDown | KeyCode::Char(' ') => Some(s.saturating_add(10)),
        KeyCode::PageUp => Some(s.saturating_sub(10)),
        KeyCode::Home | KeyCode::Char('g') => Some(0),
        KeyCode::End | KeyCode::Char('G') => Some(app.help_max),
        _ => Some(s),
    }
    .map(|s| s.min(app.help_max));
}

/// SPM's removal choices: what each does, native's flags for it, and
/// whether it can break other packages.
const REMOVE_HOW: [(&str, &[&str], bool); 7] = [
    ("Everything: package, dependencies, configs and what needs it", &["--cascade", "--purge"], false),
    ("Package, dependencies and configs", &["--purge"], false),
    ("Package and configs", &["--purge", "--keep-deps"], false),
    ("Package and dependencies", &[], false),
    ("Package only", &["--keep-deps"], false),
    ("Force: ignore what needs it", &["--nodeps", "--keep-deps"], true),
    ("Force, with configs", &["--nodeps", "--keep-deps", "--purge"], true),
];

#[derive(Default)]
struct Hit {
    tabs: Vec<(u16, u16, View)>,
    tabs_y: u16,
    list: Rect,
    preview: Rect,
    /// The removal menu's choice rows.
    menu: Rect,
    /// The details pane's "source" button.
    source: Rect,
    /// The open box's buttons, and the key each stands for.
    buttons: Vec<(Rect, KeyCode)>,
}

/// How well `name` matches `q`: lower is better; None if it doesn't.
fn score(name: &str, q: &str) -> Option<usize> {
    if q.is_empty() {
        return Some(0);
    }
    let n = name.to_lowercase();
    if n == q {
        return Some(0);
    }
    if n.starts_with(q) {
        return Some(1);
    }
    if let Some(i) = n.find(q) {
        return Some(10 + i);
    }
    // Every character in order, gaps cost.
    let mut gaps = 0;
    let mut chars = n.chars();
    for qc in q.chars() {
        let mut skipped = 0;
        loop {
            match chars.next() {
                Some(c) if c == qc => break,
                Some(_) => skipped += 1,
                None => return None,
            }
        }
        gaps += skipped;
    }
    Some(100 + gaps)
}

impl App {
    fn rows_for(view: View, data: &Data) -> Vec<Row> {
        let have: HashMap<&str, &Package> = data.installed.iter().map(|p| (p.name.as_str(), p)).collect();
        let repo_color = |r: &str| match r {
            "forge" => FROST,
            "local" | "" => PURPLE,
            _ if data.cfg.is_upstream(r) => YELLOW,
            _ => BLUE,
        };
        match view {
            View::Install => {
                // SPM's order: installed first, then repo priority (forge, then
                // upstream as pacman.conf had them), then name. Matches keep it.
                let rank: HashMap<&str, usize> = data.cfg.repos.iter().map(|r| r.name.as_str()).chain(data.cfg.upstream.iter().map(|u| u.name.as_str())).enumerate().map(|(i, n)| (n, i)).collect();
                let mut seen = BTreeSet::new();
                let mut pkgs: Vec<&SyncPkg> = data.repo.iter().filter(|sp| seen.insert(sp.pkg.name.as_str())).collect();
                pkgs.sort_by_cached_key(|&sp| (!have.contains_key(sp.pkg.name.as_str()), rank.get(sp.repo.as_str()).copied().unwrap_or(usize::MAX), sp.pkg.name.as_str()));
                let mut rows: Vec<Row> = pkgs
                    .into_iter()
                    .map(|sp| Row {
                        name: sp.pkg.name.clone(),
                        version: sp.pkg.version.clone(),
                        extra: sp.repo.clone(),
                        extra_color: repo_color(&sp.repo),
                        installed: have.contains_key(sp.pkg.name.as_str()),
                        desc: sp.pkg.description.clone(),
                    })
                    .collect();
                // The AUR last, as SPM had it.
                // There are a lot of them: made side by side.
                let aur: Vec<&native_core::aur::AurPkg> = data.aur.values().collect();
                let chunk = aur.len().div_ceil(std::thread::available_parallelism().map_or(4, |n| n.get())).max(1);
                std::thread::scope(|s| {
                    let have = &have;
                    let parts: Vec<_> = aur
                        .chunks(chunk)
                        .map(|part| {
                            s.spawn(move || {
                                part.iter()
                                    .map(|a| Row {
                                        name: a.name.clone(),
                                        version: a.version.clone(),
                                        extra: "aur".into(),
                                        extra_color: PURPLE,
                                        installed: have.contains_key(a.name.as_str()),
                                        desc: a.description.clone(),
                                    })
                                    .collect::<Vec<Row>>()
                            })
                        })
                        .collect();
                    for p in parts {
                        rows.extend(p.join().unwrap_or_default());
                    }
                });
                rows
            }
            View::Remove => data
                .installed
                .iter()
                .map(|p| Row {
                    name: p.name.clone(),
                    version: p.version.clone(),
                    extra: if p.explicit { "explicit".into() } else { "dependency".into() },
                    extra_color: if p.explicit { FROST } else { DIM },
                    installed: true,
                    desc: data.notes.get(&p.name).cloned().unwrap_or_else(|| p.description.clone()),
                })
                .collect(),
            View::Updates => data
                .updates
                .iter()
                .map(|(n, old, new)| Row {
                    name: n.clone(),
                    version: old.clone(),
                    extra: if old == new { "rebuild".into() } else { format!("→ {new}") },
                    extra_color: GREEN,
                    installed: true,
                    desc: have.get(n.as_str()).map(|p| p.description.clone()).unwrap_or_default(),
                })
                // As yay listed them: what no repo has, so nothing here updates.
                .chain(data.foreign.iter().filter_map(|n| have.get(n.as_str())).map(|p| Row {
                    name: p.name.clone(),
                    version: p.version.clone(),
                    extra: "not in any repo".into(),
                    extra_color: YELLOW,
                    installed: true,
                    desc: p.description.clone(),
                }))
                .collect(),
            View::Downgrade => data
                .older
                .iter()
                .filter_map(|(n, vs)| have.get(n.as_str()).map(|p| (p, vs)))
                .map(|(p, vs)| Row {
                    name: p.name.clone(),
                    version: p.version.clone(),
                    extra: format!("{} older", vs.len()),
                    extra_color: ORANGE,
                    installed: true,
                    desc: format!("back to {}", vs.join(", ")),
                })
                .collect(),
            View::Orphans => {
                let g = Graph::new(&data.installed);
                g.orphans()
                    .into_iter()
                    .filter_map(|n| have.get(n))
                    .map(|p| Row { name: p.name.clone(), version: p.version.clone(), extra: "orphan".into(), extra_color: YELLOW, installed: true, desc: p.description.clone() })
                    .collect()
            }
            View::History => data
                .history
                .iter()
                .map(|h| Row {
                    name: h.package.clone(),
                    version: match (&h.old_version, &h.new_version) {
                        (Some(o), Some(n)) if o != n => format!("{o} → {n}"),
                        (_, Some(n)) => n.clone(),
                        (Some(o), None) => o.clone(),
                        _ => String::new(),
                    },
                    extra: h.action.clone(),
                    extra_color: match h.action.as_str() {
                        "installed" => GREEN,
                        "removed" => RED,
                        "downgraded" => ORANGE,
                        "upgraded" => FROST,
                        _ => DIM,
                    },
                    installed: have.contains_key(h.package.as_str()),
                    desc: h.time.clone(),
                })
                .collect(),
            View::Apps => data
                .apps
                .iter()
                .map(|i| {
                    let (extra, extra_color) = apps::extra(i);
                    Row { name: i.name.clone(), version: i.version.clone().unwrap_or_default(), extra, extra_color, installed: i.installed(), desc: apps::desc(i) }
                })
                .collect(),
        }
    }

    /// The Downgrade view's second step: the cached versions of one package.
    fn pick_version(&mut self, name: &str, data: &Data) {
        let cur = data.installed.iter().find(|p| p.name == name).map(|p| p.version.clone()).unwrap_or_default();
        let vs = data.older.get(name).cloned().unwrap_or_default();
        self.rows = vs
            .iter()
            .map(|v| Row { name: name.to_string(), version: v.clone(), extra: "cached".into(), extra_color: ORANGE, installed: false, desc: format!("from {cur}, held there afterwards") })
            .collect();
        self.versions_of = Some(name.to_string());
        self.query.clear();
        self.refilter();
    }

    fn refilter(&mut self) {
        let q = self.query.to_lowercase();
        let by_version = self.versions_of.is_some();
        fn key(r: &Row, by_version: bool) -> &str {
            if by_version { &r.version } else { &r.name }
        }
        let mut hits: Vec<(usize, usize)> = self.rows.iter().enumerate().filter_map(|(i, r)| score(key(r, by_version), &q).map(|s| (s, i))).collect();
        // No query: the list's own order. A query: best match, then shortest name, then that order.
        if self.view != View::History && !q.is_empty() {
            hits.sort_by_key(|&(s, i)| (s, self.rows[i].name.len(), i));
        }
        self.shown = hits.into_iter().map(|(_, i)| i).collect();
        self.state.select(if self.shown.is_empty() { None } else { Some(0) });
        self.preview_scroll = 0;
    }

    fn switch(&mut self, view: View, data: &Data) {
        self.view = view;
        self.versions_of = None;
        self.rows = App::rows_for(view, data);
        self.marked.clear();
        self.query.clear();
        self.refilter();
    }

    /// The same view with fresh data, keeping the query and the place in the list.
    fn reload(&mut self, data: &Data) {
        let (query, at) = (std::mem::take(&mut self.query), self.current().map(|r| r.name.clone()));
        let view = self.view;
        self.switch(view, data);
        self.query = query;
        self.refilter();
        if let Some(i) = at.and_then(|n| self.shown.iter().position(|&i| self.rows[i].name == n)) {
            self.state.select(Some(i));
        }
    }

    fn current(&self) -> Option<&Row> {
        self.state.selected().and_then(|i| self.shown.get(i)).map(|&i| &self.rows[i])
    }

    /// Open the note box on the highlighted package, if it's installed,
    /// with its note to edit.
    fn open_note(&mut self, data: &Data) {
        let Some(name) = self.current().map(|r| r.name.clone()) else { return };
        if data.installed.iter().any(|p| p.name == name) {
            let text = data.notes.get(&name).cloned().unwrap_or_default();
            self.note = Some((name, text));
        }
    }

    /// Open the source viewer on the highlighted package: forge's tree, or
    /// the AUR for an AUR package forge doesn't have.
    fn open_source(&mut self, data: &Data) {
        let Some(name) = self.current().map(|r| r.name.clone()) else { return };
        let aur = data.aur.get(&name).map(|a| a.base.clone());
        let missing = match data.winner.get(&name).map(|&i| data.repo[i].repo.as_str()) {
            Some(r) if data.cfg.is_upstream(r) => format!("{name} isn't in forge's tree yet: it comes from {r}, upstream. forge takes in what's installed at its next cycle."),
            Some(r) => format!("{name} is in {r} but not in forge's tree"),
            None => format!("{name} isn't in forge's tree, and no repo has it"),
        };
        self.source = Some(source::Source::open(&name, aur, missing));
    }

    /// Ask before sandboxing the highlighted package, with what makes it a poor app.
    fn ask_sandbox(&mut self, data: &Data) {
        let Some(name) = self.current().map(|r| r.name.clone()) else { return };
        let aur = data.aur.contains_key(&name);
        if !data.winner.contains_key(&name) && !data.installed.iter().any(|p| p.name == name) && !aur {
            return;
        }
        let files = if data.installed.iter().any(|p| p.name == name) { data.db.package(&name).ok().flatten().map(|p| p.files).unwrap_or_default() } else { vec![] };
        let g = Graph::new(&data.installed);
        let needed = g.needed_by(&name);
        let terminal = !files.is_empty() && !files.iter().any(|f| f.starts_with("usr/share/applications/") && f.ends_with(".desktop"));
        self.confirm = Some(apps::Confirm { warnings: apps::warnings(&files, &needed), known: native_core::apps::known(&name), terminal, aur, name });
    }

    fn targets(&self) -> Vec<String> {
        if self.marked.is_empty() { self.current().map(|r| vec![r.name.clone()]).unwrap_or_default() } else { self.marked.iter().cloned().collect() }
    }

    fn step(&mut self, by: isize) {
        if self.shown.is_empty() {
            return;
        }
        let cur = self.state.selected().unwrap_or(0) as isize;
        let next = (cur + by).clamp(0, self.shown.len() as isize - 1);
        self.state.select(Some(next as usize));
        self.preview_scroll = 0;
    }
}

const ART: [&str; 4] = [
    "             _    _            ",
    " _ _   __ _ | |_ (_)__ __  ___ ",
    "| ' \\ / _` ||  _|| |\\ V / / -_)",
    "|_||_|\\__,_| \\__||_| \\_/  \\___|",
];

fn header(data: &Data) -> Text<'static> {
    let kv = |k: &str, v: String| vec![Span::styled(format!("{k} "), Style::new().fg(DIM)), Span::styled(v, Style::new().fg(SNOW).add_modifier(Modifier::BOLD))];
    let g = Graph::new(&data.installed);
    let mut lines = vec![];
    let updates = if data.updates.is_empty() {
        vec![Span::styled("up to date", Style::new().fg(GREEN).add_modifier(Modifier::BOLD))]
    } else {
        vec![Span::styled(data.updates.len().to_string(), Style::new().fg(YELLOW).add_modifier(Modifier::BOLD)), Span::styled(if data.updates.len() == 1 { " update" } else { " updates" }, Style::new().fg(DIM))]
    };
    // Said only when it matters: the lists are over a day old, so "up to date" may not be.
    let stale = match data.checked {
        None => Some("never looked for updates".to_string()),
        Some(t) if t.elapsed().is_ok_and(|a| a.as_secs() > 86400) => t.duration_since(std::time::UNIX_EPOCH).ok().map(|d| format!("last looked for updates {}", native_core::ui::when(d.as_secs() as i64))),
        Some(_) => None,
    };
    let stale = match stale {
        Some(t) => vec![Span::raw("  "), Span::styled(t, Style::new().fg(YELLOW)), Span::styled(" · Ctrl+R looks now", Style::new().fg(DIM))],
        None => vec![],
    };
    let gap = || vec![Span::raw("  ")];
    // Three lines, each a little longer than the one above, beside the art's lower three.
    let rows: [Vec<Span>; 4] = [
        vec![],
        vec![
            Span::styled("native ", Style::new().fg(FROST).add_modifier(Modifier::BOLD)),
            Span::styled(env!("CARGO_PKG_VERSION"), Style::new().fg(DIM)),
        ],
        [
            kv("packages", data.installed.len().to_string()),
            gap(),
            kv("explicit", data.installed.iter().filter(|p| p.explicit).count().to_string()),
            gap(),
            kv("sandboxed", data.apps.iter().filter(|a| a.installed()).count().to_string()),
            gap(),
            kv("orphans", g.orphans().len().to_string()),
        ]
        .concat(),
        [kv("cache", native_core::ui::human(data.cache)), gap(), updates, stale].concat(),
    ];
    for (art, r) in ART.iter().zip(rows) {
        let mut spans = vec![Span::styled(format!(" {art} "), Style::new().fg(WHITE))];
        spans.extend(r);
        lines.push(Line::from(spans));
    }
    Text::from(lines)
}

/// A box's buttons on one row, as nattop draws them: the lit one (`focus`,
/// moved with ←/→) is what Enter does. Returns where each is, for the mouse.
/// `hint` follows them, dim.
pub(crate) fn buttons(f: &mut ratatui::Frame, row: Rect, items: &[(&str, KeyCode)], hint: &str, focus: usize) -> Vec<(Rect, KeyCode)> {
    let mut hits = vec![];
    let mut x = row.x;
    for (i, (label, key)) in items.iter().enumerate() {
        let text = format!(" {label} ");
        let w = (text.chars().count() as u16).min(row.right().saturating_sub(x));
        if w == 0 {
            break;
        }
        let r = Rect::new(x, row.y, w, 1);
        let style = if i == focus.min(items.len() - 1) { Style::new().fg(FROST).add_modifier(Modifier::REVERSED | Modifier::BOLD) } else { Style::new().fg(DIM).add_modifier(Modifier::REVERSED) };
        f.render_widget(Span::styled(text, style), r);
        hits.push((r, *key));
        x += w + 1;
    }
    if !hint.is_empty() && x + 1 < row.right() {
        f.render_widget(Span::styled(hint.to_string(), Style::new().fg(DIM)), Rect::new(x + 1, row.y, row.right() - x - 1, 1));
    }
    hits
}

const KEY: usize = 14;

fn kv_line(k: &str, v: Vec<Span<'static>>) -> Line<'static> {
    let mut spans = vec![Span::styled(format!("{k:<KEY$}"), Style::new().fg(DIM))];
    spans.extend(v);
    Line::from(spans)
}

/// A key with a list of words, wrapped to `width` and indented under the key.
/// Nothing at all when the list is empty.
fn kv_words(lines: &mut Vec<Line<'static>>, k: &str, items: Vec<(String, Color)>, width: usize) {
    if items.is_empty() {
        return;
    }
    let room = width.saturating_sub(KEY).max(10);
    let mut cur: Vec<Span<'static>> = vec![];
    let mut used = 0;
    let mut first = true;
    let mut flush = |cur: &mut Vec<Span<'static>>, first: &mut bool| {
        let key = if *first { k } else { "" };
        lines.push(kv_line(key, std::mem::take(cur)));
        *first = false;
    };
    for (w, color) in items {
        let n = w.chars().count();
        if used > 0 && used + 2 + n > room {
            flush(&mut cur, &mut first);
            used = 0;
        }
        if used > 0 {
            cur.push(Span::raw("  "));
            used += 2;
        }
        cur.push(Span::styled(w, Style::new().fg(color)));
        used += n;
    }
    flush(&mut cur, &mut first);
}

/// A key's long value wraps under the value, not back under the key.
fn hang(text: Text<'static>, width: usize) -> Text<'static> {
    let mut out: Vec<Line<'static>> = vec![];
    for line in text.lines {
        let keyed = line.spans.len() > 1 && line.spans[0].content.chars().count() == KEY && line.spans[0].style.fg == Some(DIM);
        let total: usize = line.spans.iter().map(|s| s.content.chars().count()).sum();
        if !keyed || total <= width || width < KEY + 8 {
            out.push(line);
            continue;
        }
        let room = width - KEY;
        // Each row and how far in it starts.
        let mut rows: Vec<(usize, Vec<Span<'static>>)> = vec![(KEY, vec![])];
        let mut used = 0;
        for s in line.spans.iter().skip(1) {
            for word in s.content.split_inclusive(' ') {
                let mut word = word.to_string();
                let n = word.trim_end().chars().count();
                if n > room {
                    // A URL or a path too long for the column: lines of its own, further left.
                    let all: Vec<char> = word.trim().chars().collect();
                    for part in all.chunks(width - 2) {
                        rows.push((2, vec![Span::styled(part.iter().collect::<String>(), s.style)]));
                    }
                    rows.push((KEY, vec![]));
                    used = 0;
                    continue;
                }
                if used > 0 && used + n > room {
                    rows.push((KEY, vec![]));
                    used = 0;
                }
                if used == 0 {
                    word = word.trim_start().to_string();
                }
                while word.trim_end().chars().count() > room - used {
                    let head: String = word.chars().take(room - used).collect();
                    word = word.chars().skip(room - used).collect();
                    rows.last_mut().unwrap().1.push(Span::styled(head, s.style));
                    rows.push((KEY, vec![]));
                    used = 0;
                }
                used += word.chars().count();
                rows.last_mut().unwrap().1.push(Span::styled(word, s.style));
            }
        }
        let mut key = Some(line.spans[0].clone());
        for (indent, row) in rows.into_iter().filter(|(_, r)| r.iter().any(|s| !s.content.trim().is_empty())) {
            if indent != KEY && let Some(k) = key.take() {
                out.push(Line::from(k));
            }
            let mut row = row;
            if let Some(last) = row.last_mut() {
                *last = Span::styled(last.content.trim_end().to_string(), last.style);
            }
            let lead = match key.take() {
                Some(k) if indent == KEY => k,
                _ => Span::raw(" ".repeat(indent)),
            };
            out.push(Line::from(std::iter::once(lead).chain(row).collect::<Vec<_>>()));
        }
    }
    Text::from(out)
}

fn plain(items: &[String], color: Color) -> Vec<(String, Color)> {
    items.iter().map(|i| (i.clone(), color)).collect()
}

/// An AUR package: what helps decide whether to trust it, and how it gets here.
fn aur_details(lines: &mut Vec<Line<'static>>, a: &native_core::aur::AurPkg) {
    lines.push(kv_line("status", vec![Span::styled("○ not installed", Style::new().fg(YELLOW).add_modifier(Modifier::BOLD))]));
    lines.push(kv_line("source", vec![Span::styled("AUR", Style::new().fg(PURPLE)), Span::styled("  forge builds it (minutes), then it installs", Style::new().fg(DIM))]));
    lines.push(kv_line("votes", vec![Span::raw(a.votes.to_string()), Span::styled(format!("  popularity {:.2}", a.popularity), Style::new().fg(DIM))]));
    lines.push(kv_line(
        "maintainer",
        vec![match &a.maintainer {
            Some(m) => Span::raw(m.clone()),
            None => Span::styled("none (orphaned)", Style::new().fg(RED)),
        }],
    ));
    lines.push(kv_line("updated", vec![Span::raw(native_core::ui::when(a.last_modified))]));
    if let Some(t) = a.out_of_date {
        lines.push(kv_line("out of date", vec![Span::styled(format!("flagged {}", native_core::ui::when(t)), Style::new().fg(RED))]));
    }
    if a.base != a.name {
        lines.push(kv_line("base", vec![Span::raw(a.base.clone())]));
    }
    lines.push(kv_line("url", vec![Span::styled(a.url.clone(), Style::new().fg(BLUE))]));
    lines.push(kv_line("page", vec![Span::styled(format!("https://aur.archlinux.org/packages/{}", a.name), Style::new().fg(BLUE))]));
    lines.push(Line::raw(""));
    lines.push(Line::styled("Anyone can upload to the AUR: read its PKGBUILD on the page above before installing.", Style::new().fg(DIM)));
}

fn preview(app: &App, data: &Data, width: usize) -> Text<'static> {
    let Some(row) = app.current() else { return Text::default() };
    if app.view == View::Apps {
        return data.apps.iter().find(|i| i.name == row.name).map(|i| apps::preview(i, width)).unwrap_or_default();
    }
    let installed = data.installed.iter().find(|p| p.name == row.name);
    let sp = data.winner.get(&row.name).map(|&i| &data.repo[i]);
    let mut lines: Vec<Line> = vec![];
    let aur = data.aur.get(&row.name);
    let title_repo = installed.map(|p| p.repo.clone()).filter(|r| !r.is_empty()).or_else(|| sp.map(|s| s.repo.clone())).or_else(|| aur.map(|_| "aur".into())).unwrap_or_default();
    let version = installed.map(|p| p.version.clone()).or_else(|| sp.map(|s| s.pkg.version.clone())).or_else(|| aur.map(|a| a.version.clone())).unwrap_or_default();
    lines.push(Line::from(vec![
        Span::styled(row.name.clone(), Style::new().fg(FROST).add_modifier(Modifier::BOLD)),
        Span::raw(" "),
        Span::styled(version, Style::new().fg(SNOW).add_modifier(Modifier::BOLD)),
        Span::raw(" "),
        Span::styled(title_repo.clone(), Style::new().fg(if title_repo == "aur" { PURPLE } else if data.cfg.is_upstream(&title_repo) { YELLOW } else { FROST })),
    ]));
    let desc = installed.map(|p| p.description.clone()).or_else(|| sp.map(|s| s.pkg.description.clone())).or_else(|| aur.map(|a| a.description.clone())).unwrap_or_default();
    lines.push(Line::styled(desc, Style::new().fg(SNOW)));
    lines.push(Line::raw(""));
    if data.cfg.is_prebuilt(&row.name) {
        lines.push(kv_line("prebuilt", vec![Span::styled("the distro's binary", Style::new().fg(YELLOW)), Span::styled("  forge doesn't build it (Ctrl+B)", Style::new().fg(DIM))]));
    } else if app.prebuilt.contains(&row.name) {
        lines.push(kv_line("prebuilt", vec![Span::styled("installs as the distro's binary", Style::new().fg(YELLOW)), Span::styled("  forge won't build it (Ctrl+B)", Style::new().fg(DIM))]));
    }
    let g = Graph::new(&data.installed);
    match installed {
        Some(p) => {
            lines.push(kv_line("status", vec![Span::styled("● installed", Style::new().fg(GREEN).add_modifier(Modifier::BOLD)), Span::styled(if p.explicit { "  explicitly" } else { "  as a dependency" }, Style::new().fg(DIM))]));
            if let Some(n) = data.notes.get(&p.name) {
                lines.push(kv_line("note", vec![Span::styled(n.clone(), Style::new().fg(GREEN))]));
            }
            if data.foreign.contains(&p.name) {
                lines.push(kv_line("repo", vec![Span::styled("none", Style::new().fg(YELLOW)), Span::styled("  no repo has it, so nothing updates it", Style::new().fg(DIM))]));
            }
            if let Some(s) = sp
                && s.pkg.version != p.version
            {
                lines.push(kv_line("repo has", vec![Span::styled(format!("{} ({})", s.pkg.version, s.repo), Style::new().fg(YELLOW))]));
            }
            lines.push(kv_line("size", vec![Span::raw(native_core::ui::human(p.size.max(0) as u64))]));
            lines.push(kv_line("url", vec![Span::styled(p.url.clone(), Style::new().fg(BLUE))]));
            kv_words(&mut lines, "depends on", plain(&p.depends, SNOW), width);
            let needed: Vec<String> = g.needed_by(&p.name).iter().map(|s| s.to_string()).collect();
            kv_words(&mut lines, "needed by", plain(&needed, FROST), width);
            let chains = g.why(&p.name);
            if !p.explicit && !chains.is_empty() {
                let c = chains.iter().min_by_key(|c| c.len()).unwrap();
                lines.push(kv_line("pulled in by", vec![Span::styled(c[..c.len() - 1].join(" → "), Style::new().fg(FROST))]));
            }
            let cfgs: Vec<String> = p.backup.iter().map(|(f, _)| format!("/{f}")).collect();
            kv_words(&mut lines, "config", plain(&cfgs, SNOW), width);
            lines.push(kv_line("packager", vec![Span::styled(p.packager.clone(), Style::new().fg(DIM))]));
            let all = data.db.package(&p.name).ok().flatten().map(|p| p.files).unwrap_or_default();
            let files: Vec<&String> = all.iter().filter(|f| !f.ends_with('/')).collect();
            lines.push(Line::raw(""));
            lines.push(Line::styled(format!("files ({})", files.len()), Style::new().fg(DIM)));
            for f in files.iter().take(60) {
                lines.push(Line::styled(format!("  /{f}"), Style::new().fg(SNOW)));
            }
        }
        None => match sp {
            Some(s) => {
                lines.push(kv_line("status", vec![Span::styled("○ not installed", Style::new().fg(YELLOW).add_modifier(Modifier::BOLD))]));
                if data.is_new(&row.name) {
                    lines.push(kv_line("new", vec![Span::styled("since your last update: installing updates the system first", Style::new().fg(YELLOW))]));
                }
                if data.cfg.is_upstream(&s.repo) {
                    lines.push(kv_line("source", vec![Span::styled("upstream", Style::new().fg(YELLOW)), Span::styled("  forge adopts it once installed", Style::new().fg(DIM))]));
                }
                lines.push(kv_line("download", vec![Span::raw(native_core::ui::human(s.csize))]));
                lines.push(kv_line("size", vec![Span::raw(native_core::ui::human(s.pkg.size.max(0) as u64))]));
                lines.push(kv_line("url", vec![Span::styled(s.pkg.url.clone(), Style::new().fg(BLUE))]));
                let deps: Vec<(String, Color)> = s.pkg.depends.iter().map(|d| (d.clone(), if g.get(native_core::pkginfo::parse_dep(d).name).is_some() { GREEN } else { YELLOW })).collect();
                if !deps.is_empty() {
                    kv_words(&mut lines, "depends on", deps, width);
                    lines.push(kv_line("", vec![Span::styled("green: you have it · yellow: comes along", Style::new().fg(DIM))]));
                }
                if !s.pkg.optdepends.is_empty() {
                    lines.push(Line::raw(""));
                    lines.push(Line::styled("optional", Style::new().fg(DIM)));
                    for o in &s.pkg.optdepends {
                        lines.push(Line::styled(format!("  {o}"), Style::new().fg(SNOW)));
                    }
                }
                lines.push(kv_line("packager", vec![Span::styled(s.pkg.packager.clone(), Style::new().fg(DIM))]));
            }
            None => match data.aur.get(&row.name) {
                Some(a) => aur_details(&mut lines, a),
                None => lines.push(Line::styled("no longer installed, and no repo has it", Style::new().fg(DIM))),
            },
        },
    }
    Text::from(lines)
}

fn draw(f: &mut ratatui::Frame, app: &mut App, data: &Data) {
    app.hit.buttons.clear();
    if app.menu.is_none() && app.note.is_none() && app.mark.is_none() && app.perms.is_none() && app.confirm.is_none() {
        app.focus = 0;
    }
    let [top, tabs, body, foot] = Layout::vertical([Constraint::Length(5), Constraint::Length(1), Constraint::Min(5), Constraint::Length(1)]).areas(f.area());
    f.render_widget(Paragraph::new(header(data)), top);

    let mut tab_spans = vec![Span::raw(" ")];
    let mut x = tabs.x + 1;
    app.hit.tabs.clear();
    app.hit.tabs_y = tabs.y;
    for v in VIEWS {
        let count = match v {
            View::Updates if !data.updates.is_empty() => format!(" {}", data.updates.len()),
            _ => String::new(),
        };
        let label = format!(" {}{count} ", v.title());
        let w = label.chars().count() as u16;
        app.hit.tabs.push((x, x + w, v));
        x += w + 1;
        tab_spans.push(if v == app.view {
            Span::styled(label, Style::new().fg(Color::Rgb(0x2e, 0x34, 0x40)).bg(FROST).add_modifier(Modifier::BOLD))
        } else {
            Span::styled(label, Style::new().fg(DIM))
        });
        tab_spans.push(Span::raw(" "));
    }
    f.render_widget(Paragraph::new(Line::from(tab_spans)), tabs);

    let [left, right] = Layout::horizontal([Constraint::Percentage(100 - app.preview_pct), Constraint::Percentage(app.preview_pct)]).areas(body);
    let block = |title: String| Block::bordered().border_type(BorderType::Rounded).border_style(Style::new().fg(BORDER)).title(Span::styled(title, Style::new().fg(FROST).add_modifier(Modifier::BOLD)));

    let heading = match &app.versions_of {
        Some(n) => format!(" Downgrade {n} "),
        None => format!(" {} ", app.view.heading()),
    };
    let lb = block(heading);
    let inner = lb.inner(left);
    f.render_widget(lb, left);
    let [qa, la] = Layout::vertical([Constraint::Length(2), Constraint::Min(1)]).areas(inner);
    let count = format!("{}/{}{} ", app.shown.len(), app.rows.len(), if app.marked.is_empty() { String::new() } else { format!(" · {} marked", app.marked.len()) });
    let qw = qa.width as usize;
    let qline = Line::from(vec![
        Span::styled(" › ", Style::new().fg(FROST).add_modifier(Modifier::BOLD)),
        Span::styled(app.query.clone(), Style::new().fg(SNOW).add_modifier(Modifier::BOLD)),
        Span::raw(" ".repeat(qw.saturating_sub(4 + app.query.chars().count() + count.chars().count()))),
        Span::styled(count, Style::new().fg(DIM)),
    ]);
    f.render_widget(Paragraph::new(vec![qline, Line::styled("─".repeat(qw), Style::new().fg(BORDER))]), qa);
    // The terminal's own cursor, in the shape and blink the user set; a box drawn over it takes it.
    if app.menu.is_none() && app.note.is_none() && app.perms.is_none() && app.confirm.is_none() && app.help.is_none() && app.source.is_none() {
        f.set_cursor_position((qa.x + 3 + app.query.chars().count() as u16, qa.y));
    }

    let width = la.width as usize;
    app.page = (la.height as usize).max(1);
    app.hit.list = la;
    app.hit.preview = right;
    // Only the rows on screen are built (the AUR alone is 100k+).
    let h = la.height as usize;
    let sel = app.state.selected().unwrap_or(0);
    if sel < app.top {
        app.top = sel;
    } else if sel >= app.top + h {
        app.top = sel + 1 - h;
    }
    app.top = app.top.min(app.shown.len().saturating_sub(h));
    // Columns sized to what's on screen, the description gets what's left.
    let visible = app.shown.iter().skip(app.top).take(h);
    let (mut nw, mut vw, mut ew) = (8, 6, 5);
    for &i in visible {
        let r = &app.rows[i];
        nw = nw.max(r.name.chars().count());
        vw = vw.max(r.version.chars().count());
        ew = ew.max(r.extra.chars().count());
    }
    let room = width.saturating_sub(4 + 3);
    let ew = ew.min(20);
    let vw = vw.min(26).min(room / 3);
    let nw = nw.min(room.saturating_sub(vw + ew).max(8)).min(32);
    let fit = |s: &str, w: usize| -> String {
        let n = s.chars().count();
        if n > w { format!("{}…", s.chars().take(w.saturating_sub(1)).collect::<String>()) } else { format!("{s:<w$}") }
    };
    let items: Vec<ListItem> = app
        .shown
        .iter()
        .skip(app.top)
        .take(h)
        .map(|&i| {
            let r = &app.rows[i];
            let mark = if app.marked.contains(&r.name) { Span::styled("✓ ", Style::new().fg(GREEN).add_modifier(Modifier::BOLD)) } else { Span::raw("  ") };
            let dot = if r.installed { Span::styled("● ", Style::new().fg(GREEN)) } else { Span::styled("○ ", Style::new().fg(DIM)) };
            let used = 4 + nw + 1 + vw + 1 + ew + 1;
            let desc = fit(&r.desc, width.saturating_sub(used));
            ListItem::new(Line::from(vec![
                mark,
                dot,
                Span::styled(fit(&r.name, nw), Style::new().fg(SNOW).add_modifier(Modifier::BOLD)),
                Span::raw(" "),
                Span::styled(fit(&r.version, vw), Style::new().fg(DIM)),
                Span::raw(" "),
                if app.prebuilt.contains(&r.name) || data.cfg.is_prebuilt(&r.name) {
                    Span::styled(fit("prebuilt", ew), Style::new().fg(YELLOW))
                } else {
                    Span::styled(fit(&r.extra, ew), Style::new().fg(r.extra_color))
                },
                Span::raw(" "),
                Span::styled(desc, Style::new().fg(DIM)),
            ]))
        })
        .collect();
    let list = List::new(items).highlight_style(Style::new().bg(SELECT)).highlight_symbol("");
    let mut window = ListState::default();
    window.select(app.state.selected().map(|s| s - app.top));
    f.render_stateful_widget(list, la, &mut window);
    if app.shown.is_empty() {
        let why = if !app.rows.is_empty() {
            format!("nothing matches \u{201c}{}\u{201d}", app.query)
        } else {
            match app.view {
                View::Downgrade => "Nothing to go back to: no older version of an installed package is in the cache.",
                View::Updates => "Everything is up to date.",
                View::Orphans => "No orphans: every dependency is still needed by something.",
                View::Apps => "Nothing is sandboxed. Ctrl+S on a package in Install or Remove sandboxes it.",
                View::History => "Nothing has been installed or removed yet.",
                _ => "No packages: Ctrl+R downloads the package lists.",
            }
            .to_string()
        };
        f.render_widget(Paragraph::new(Span::styled(why, Style::new().fg(DIM))).wrap(Wrap { trim: true }), Rect::new(la.x + 2, la.y, la.width.saturating_sub(4), la.height));
    }

    let title = " Package Details ".to_string();
    let button = " ^P source ";
    let rb = block(title).title(Line::styled(button, Style::new().fg(BLUE)).right_aligned());
    let bw = button.chars().count() as u16;
    app.hit.source = Rect::new((right.x + right.width).saturating_sub(bw + 1), right.y, bw, 1);
    let pw = rb.inner(right).width as usize;
    f.render_widget(Paragraph::new(hang(preview(app, data, pw), pw)).block(rb).wrap(Wrap { trim: false }).scroll((app.preview_scroll, 0)), right);

    let hint = if app.versions_of.is_some() { "Enter downgrade to it · Esc back" } else { app.view.hint() };
    // Whole keys only, as many as fit; "? all keys" always does.
    let rest: Vec<String> = KEYS.iter().map(|(k, d)| format!("{k} {d}")).collect();
    let room = foot.width as usize;
    let mut keys = String::new();
    for (i, item) in hint.split(" · ").map(String::from).chain(rest.iter().cloned()).enumerate() {
        let add = if i == 0 { format!(" {item}") } else { format!(" · {item}") };
        let reserve = if keys.contains(&rest[0]) || item == rest[0] { 0 } else { rest[0].chars().count() + 3 };
        if keys.chars().count() + add.chars().count() + reserve > room {
            if reserve > 0 {
                keys.push_str(&format!(" · {}", rest[0]));
            }
            break;
        }
        keys.push_str(&add);
    }
    match &app.status {
        Some((text, error)) => f.render_widget(Paragraph::new(Line::styled(format!(" {text}"), Style::new().fg(if *error { RED } else { DIM }))), foot),
        None => f.render_widget(Paragraph::new(Line::styled(keys, Style::new().fg(DIM))), foot),
    }

    if let Some((sel, targets)) = &app.menu {
        let area = f.area();
        // As wide as the longest choice and its flags, as far as the screen allows.
        let fw = REMOVE_HOW.iter().map(|(_, f, _)| f.join(" ").len()).max().unwrap_or(0);
        let lw = REMOVE_HOW.iter().map(|(l, _, _)| l.chars().count()).max().unwrap_or(0);
        let w = ((4 + lw + 2 + fw + 1 + 2) as u16).min(area.width.saturating_sub(4));
        let h = (REMOVE_HOW.len() as u16 + 4).min(area.height);
        let r = Rect::new(area.x + (area.width - w) / 2, area.y + area.height.saturating_sub(h) / 2, w, h);
        let what = if targets.len() == 1 { targets[0].clone() } else { format!("{} packages", targets.len()) };
        let b = block(format!(" Remove {what} "));
        let inner = b.inner(r);
        f.render_widget(Clear, r);
        f.render_widget(b, r);
        let mut lines = vec![];
        for (i, (label, flags, danger)) in REMOVE_HOW.iter().enumerate() {
            let style = if i == *sel { Style::new().bg(SELECT) } else { Style::new() };
            let room = (inner.width as usize).saturating_sub(4 + fw + 1);
            let label = if label.chars().count() > room.saturating_sub(1) { format!("{}…", label.chars().take(room.saturating_sub(2)).collect::<String>()) } else { label.to_string() };
            lines.push(Line::from(vec![
                Span::styled(format!(" {}) ", i + 1), style.fg(FROST).add_modifier(Modifier::BOLD)),
                Span::styled(format!("{label:<room$}"), style.fg(if *danger { RED } else { SNOW })),
                Span::styled(format!("{:<fw$} ", flags.join(" ")), style.fg(DIM)),
            ]));
        }
        app.hit.menu = Rect::new(inner.x, inner.y, inner.width, REMOVE_HOW.len() as u16);
        let at = Rect::new(inner.x + 1, inner.y + lines.len() as u16 + 1, inner.width.saturating_sub(2), 1);
        f.render_widget(Paragraph::new(lines), inner);
        app.hit.buttons = buttons(f, at, &[("Remove", KeyCode::Enter), ("Cancel", KeyCode::Esc)], "↑↓ or 1-7", app.focus);
    }

    if let Some((name, text)) = &app.note {
        let area = f.area();
        let w = 64.min(area.width.saturating_sub(4));
        let h = 5.min(area.height);
        let r = Rect::new(area.x + (area.width - w) / 2, area.y + area.height.saturating_sub(h) / 2, w, h);
        let b = block(format!(" Note on {name} "));
        let inner = b.inner(r);
        f.render_widget(Clear, r);
        f.render_widget(b, r);
        // The end of a long note stays in view as you type.
        let room = (inner.width as usize).saturating_sub(3);
        let shown: String = text.chars().skip(text.chars().count().saturating_sub(room)).collect();
        let lines = vec![
            Line::from(vec![Span::raw(" "), Span::styled(shown.clone(), Style::new().fg(GREEN))]),
        ];
        f.set_cursor_position((inner.x + 1 + shown.chars().count() as u16, inner.y));
        f.render_widget(Paragraph::new(lines), inner);
        app.hit.buttons = buttons(f, Rect::new(inner.x + 1, inner.y + 2, inner.width.saturating_sub(2), 1), &[("Save", KeyCode::Enter), ("Cancel", KeyCode::Esc)], "empty clears it", app.focus);
    }

    if let Some(pkgs) = &app.mark {
        let area = f.area();
        let nw = pkgs.iter().map(|(n, _)| n.chars().count()).max().unwrap_or(0);
        let shown = pkgs.len().min(area.height.saturating_sub(10) as usize).max(1);
        let w = ((nw + 30).max(60) as u16).min(area.width.saturating_sub(4));
        let h = (shown as u16 + 6 + u16::from(shown < pkgs.len())).min(area.height);
        let r = Rect::new(area.x + (area.width - w) / 2, area.y + area.height.saturating_sub(h) / 2, w, h);
        let what = if pkgs.len() == 1 { pkgs[0].0.clone() } else { format!("{} packages", pkgs.len()) };
        let b = block(format!(" Change why {what} {} installed ", if pkgs.len() == 1 { "is" } else { "are" }));
        let inner = b.inner(r);
        f.render_widget(Clear, r);
        f.render_widget(b, r);
        let mut lines: Vec<Line> = pkgs
            .iter()
            .take(shown)
            .map(|(n, explicit)| {
                let (from, to, color) = if *explicit { ("explicit", "dependency", YELLOW) } else { ("dependency", "explicit", FROST) };
                Line::from(vec![
                    Span::styled(format!(" {n:<nw$}  "), Style::new().fg(SNOW).add_modifier(Modifier::BOLD)),
                    Span::styled(from, Style::new().fg(DIM)),
                    Span::styled(" → ", Style::new().fg(DIM)),
                    Span::styled(to, Style::new().fg(color)),
                ])
            })
            .collect();
        if shown < pkgs.len() {
            lines.push(Line::styled(format!(" and {} more", pkgs.len() - shown), Style::new().fg(DIM)));
        }
        lines.push(Line::raw(""));
        if pkgs.iter().any(|(_, e)| *e) {
            lines.push(Line::styled(" A dependency nothing needs is an orphan, and Orphans removes it.", Style::new().fg(DIM)));
        } else {
            lines.push(Line::styled(" An explicit package stays until you remove it.", Style::new().fg(DIM)));
        }
        let at = Rect::new(inner.x + 1, inner.y + lines.len() as u16 + 1, inner.width.saturating_sub(2), 1);
        f.render_widget(Paragraph::new(lines), inner);
        app.hit.buttons = buttons(f, at, &[("Change", KeyCode::Enter), ("Cancel", KeyCode::Esc)], "←/→ choose", app.focus);
    }

    if let Some(p) = &mut app.perms {
        app.hit.buttons = p.draw(f, app.focus);
    }
    if let Some(c) = &app.confirm {
        app.hit.buttons = c.draw(f, app.focus);
    }

    if let Some(scroll) = app.help {
        app.help_max = help(f, f.area(), &help_rows(), scroll);
        app.help = Some(scroll.min(app.help_max));
    }

    if let Some(s) = &mut app.source {
        s.draw(f);
    }
}

/// The details pane's share of the width, kept between runs as SPM does
/// (and taken from SPM's setting the first time).
fn width_file() -> std::path::PathBuf {
    let base = std::env::var_os("XDG_STATE_HOME").map(std::path::PathBuf::from).unwrap_or_else(|| std::path::PathBuf::from(std::env::var_os("HOME").unwrap_or_default()).join(".local/state"));
    base.join("native/preview_width")
}

fn load_width() -> u16 {
    let f = width_file();
    let spm = f.parent().and_then(|p| p.parent()).map(|p| p.join("spm/preview_width"));
    [Some(f), spm]
        .into_iter()
        .flatten()
        .find_map(|p| std::fs::read_to_string(p).ok()?.trim().parse::<u16>().ok())
        .map(|w| w.clamp(10, 90))
        .unwrap_or(60)
}

fn save_width(w: u16) {
    let f = width_file();
    if let Some(dir) = f.parent() {
        let _ = std::fs::create_dir_all(dir);
    }
    let _ = std::fs::write(f, format!("{w}\n"));
}

static ENHANCED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// Into the TUI. Where the terminal supports it (kitty and others), keys
/// come unambiguous: Alt+[ isn't mistaken for the start of an escape code.
fn enter() -> ratatui::DefaultTerminal {
    let term = ratatui::init();
    use crossterm::event::{KeyboardEnhancementFlags, PushKeyboardEnhancementFlags};
    if crossterm::terminal::supports_keyboard_enhancement().unwrap_or(false)
        && crossterm::execute!(std::io::stdout(), PushKeyboardEnhancementFlags(KeyboardEnhancementFlags::DISAMBIGUATE_ESCAPE_CODES)).is_ok()
    {
        ENHANCED.store(true, std::sync::atomic::Ordering::Relaxed);
    }
    let _ = crossterm::execute!(std::io::stdout(), crossterm::event::EnableMouseCapture);
    term
}

fn leave() {
    let _ = crossterm::execute!(std::io::stdout(), crossterm::event::DisableMouseCapture);
    if ENHANCED.swap(false, std::sync::atomic::Ordering::Relaxed) {
        let _ = crossterm::execute!(std::io::stdout(), crossterm::event::PopKeyboardEnhancementFlags);
    }
    ratatui::restore();
}

/// What sandboxes `app`, whose package is `package`: one only the AUR has
/// goes through forge first, as installing it does.
fn sandbox_cmds(data: &Data, app: &str, package: &str) -> Vec<Vec<String>> {
    let sandbox = vec!["sandbox".to_string(), app.to_string()];
    if data.aur.contains_key(package) {
        let add = ["forge", "add", "--wait", "--from", "aur", package].map(String::from).to_vec();
        // Only this package (and what it brought), not everything forge has waiting.
        let build = ["forge", "build", "--wait", package].map(String::from).to_vec();
        vec![add, build, vec!["refresh".into(), "--quiet".into()], sandbox]
    } else {
        vec![sandbox]
    }
}

/// Run native with each set of arguments without leaving the TUI, for
/// changes that print nothing worth reading (a note, a permission). None when
/// sudo would ask for a password: that has to happen outside. Else how it went,
/// a failure as native's last line.
fn run_inside(cmds: &[Vec<String>]) -> Option<std::result::Result<(), String>> {
    let exe = std::env::current_exe().ok().and_then(|e| e.parent().map(|d| d.join("native"))).filter(|p| p.exists()).unwrap_or_else(|| "native".into());
    for args in cmds {
        let mut cmd = if native_core::running_as_root() {
            std::process::Command::new(&exe)
        } else {
            let mut c = std::process::Command::new("sudo");
            c.arg("-n").arg(&exe);
            c
        };
        let out = match cmd.args(args).stdin(std::process::Stdio::null()).output() {
            Ok(o) => o,
            Err(e) => return Some(Err(format!("native: {e}"))),
        };
        if !out.status.success() {
            let err = String::from_utf8_lossy(&out.stderr);
            if err.contains("password is required") {
                return None;
            }
            return Some(Err(err.lines().rev().find(|l| !l.trim().is_empty()).unwrap_or("it failed").trim().to_string()));
        }
    }
    Some(Ok(()))
}

/// Leave the TUI, run native through sudo with each set of arguments in
/// turn (stopping at one that fails; a set starting with "forge" runs forge,
/// as you), come back. `pause`: wait for Enter
/// first, so the output can be read; a failure always waits.
fn run_outside(cmds: &[Vec<String>], pause: bool) -> Result<()> {
    leave();
    // A clean screen each time, as SPM: one action's output, not the last one's too.
    eprint!("\x1b[2J\x1b[3J\x1b[H");
    // native beside this program (a build tree), else the installed one.
    let exe = std::env::current_exe().ok().and_then(|e| e.parent().map(|d| d.join("native"))).filter(|p| p.exists()).unwrap_or_else(|| "native".into());
    let mut ok = true;
    for args in cmds {
        if args.first().is_some_and(|a| a == "forge") {
            eprintln!("{} {}", native_core::ui::cb(native_core::ui::FROST, "::"), args.join(" "));
            ok = std::process::Command::new("forge").args(&args[1..]).status().is_ok_and(|s| s.success());
            if !ok {
                break;
            }
            continue;
        }
        let mut cmd = if native_core::running_as_root() {
            std::process::Command::new(&exe)
        } else {
            let mut c = std::process::Command::new("sudo");
            c.arg(&exe);
            c
        };
        ok = match cmd.args(args).status() {
            Ok(st) => st.success(),
            Err(e) => {
                eprintln!("native: {e}");
                false
            }
        };
        if !ok {
            break;
        }
    }
    if pause || !ok {
        eprint!("\n{} press Enter to go back ", native_core::ui::cb(native_core::ui::FROST, "::"));
        let mut s = String::new();
        let _ = std::io::stdin().read_line(&mut s);
    }
    Ok(())
}

/// A key while the removal menu is open: move, pick (Enter or 1-7), or
/// close (Esc). Picking gives the removal to run.
/// A key while the note box is open: Enter saves (an empty note clears it),
/// Esc leaves it as it was.
fn note_key(app: &mut App, code: KeyCode) -> Option<(Vec<Vec<String>>, bool)> {
    let (name, text) = app.note.as_mut()?;
    match code {
        KeyCode::Esc => app.note = None,
        KeyCode::Backspace => {
            text.pop();
        }
        KeyCode::Char(c) => text.push(c),
        KeyCode::Enter => {
            let text = text.trim().to_string();
            let cmd = if text.is_empty() { vec!["note".to_string(), name.clone(), "--clear".into()] } else { vec!["note".to_string(), name.clone(), text] };
            app.note = None;
            return Some((vec![cmd], false));
        }
        _ => {}
    }
    None
}

fn menu_key(app: &mut App, code: KeyCode) -> Option<(Vec<Vec<String>>, bool)> {
    let (sel, targets) = app.menu.clone()?;
    let n = REMOVE_HOW.len();
    let pick = match code {
        KeyCode::Esc => None,
        KeyCode::Up => return app.menu.replace(((sel + n - 1) % n, targets)).and(None),
        KeyCode::Down => return app.menu.replace(((sel + 1) % n, targets)).and(None),
        KeyCode::Char(c) => match c.to_digit(10).map(|d| d as usize).filter(|d| (1..=n).contains(d)) {
            Some(d) => Some(d - 1),
            None => return None,
        },
        KeyCode::Enter => Some(sel),
        _ => return None,
    };
    app.menu = None;
    let flags = REMOVE_HOW[pick?].1.iter().map(|f| f.to_string());
    Some((vec![std::iter::once("remove".to_string()).chain(flags).chain(targets).collect()], true))
}

/// What a mouse event does, as fzf: the wheel scrolls what it's over, a
/// click picks a row or a tab, a second click on the same row acts on it.
/// Returns a key to handle when the click amounts to one.
fn mouse(app: &mut App, data: &Data, m: MouseEvent) -> Option<KeyCode> {
    let at = Position::new(m.column, m.row);
    if let Some(s) = &mut app.source {
        s.mouse(m);
        return None;
    }
    if m.kind == MouseEventKind::Down(MouseButton::Left)
        && let Some(&(_, key)) = app.hit.buttons.iter().find(|(r, _)| r.contains(at))
    {
        return Some(key);
    }
    if app.note.is_some() || app.mark.is_some() {
        return None;
    }
    if app.confirm.is_some() {
        return None;
    }
    if let Some(p) = &mut app.perms {
        if m.kind == MouseEventKind::Down(MouseButton::Left) {
            p.click(m.row);
        }
        return None;
    }
    if app.help.is_some() {
        return match m.kind {
            MouseEventKind::ScrollDown => Some(KeyCode::Down),
            MouseEventKind::ScrollUp => Some(KeyCode::Up),
            _ => None,
        };
    }
    if app.menu.is_some() {
        if m.kind == MouseEventKind::Down(MouseButton::Left) && app.hit.menu.contains(at) {
            return char::from_digit((m.row - app.hit.menu.y) as u32 + 1, 10).map(KeyCode::Char);
        }
        return None;
    }
    match m.kind {
        MouseEventKind::ScrollDown if app.hit.preview.contains(at) => app.preview_scroll = app.preview_scroll.saturating_add(3),
        MouseEventKind::ScrollUp if app.hit.preview.contains(at) => app.preview_scroll = app.preview_scroll.saturating_sub(3),
        MouseEventKind::ScrollDown => app.step(3),
        MouseEventKind::ScrollUp => app.step(-3),
        MouseEventKind::Down(MouseButton::Left) if app.hit.source.contains(at) => app.open_source(data),
        MouseEventKind::Down(MouseButton::Left) if m.row == app.hit.tabs_y => {
            if let Some(&(_, _, v)) = app.hit.tabs.iter().find(|(a, b, _)| (*a..*b).contains(&m.column)) {
                app.switch(v, data);
            }
        }
        MouseEventKind::Down(MouseButton::Left) if app.hit.list.contains(at) => {
            let i = app.top + (m.row - app.hit.list.y) as usize;
            if i >= app.shown.len() {
                return None;
            }
            let again = app.last_click.is_some_and(|(t, j)| j == i && t.elapsed() < std::time::Duration::from_millis(400));
            app.state.select(Some(i));
            app.preview_scroll = 0;
            if again {
                app.last_click = None;
                return Some(KeyCode::Enter);
            }
            app.last_click = Some((std::time::Instant::now(), i));
        }
        MouseEventKind::Down(MouseButton::Right) if app.hit.list.contains(at) => {
            let i = app.top + (m.row - app.hit.list.y) as usize;
            if i < app.shown.len() {
                app.state.select(Some(i));
                return Some(KeyCode::Tab);
            }
        }
        _ => {}
    }
    None
}

/// Open the browser: on `start` with `query` typed in, or (no view given)
/// on the updates when there are some, else on installing.
fn run(cli: &Cli, start: Option<View>, query: &str) -> Result<()> {
    let mut data = Data::load(cli)?;
    let mut app = App {
        view: View::Install,
        query: String::new(),
        rows: vec![],
        shown: vec![],
        state: ListState::default(),
        marked: BTreeSet::new(),
        prebuilt: BTreeSet::new(),
        mark: None,
        preview_pct: load_width(),
        preview_scroll: 0,
        page: 20,
        versions_of: None,
        hit: Hit::default(),
        last_click: None,
        menu: None,
        note: None,
        top: 0,
        source: None,
        help: None,
        help_max: 0,
        perms: None,
        confirm: None,
        then_perms: None,
        focus: 0,
        status: None,
    };
    let view = start.unwrap_or(if data.updates.is_empty() { View::Install } else { View::Updates });
    app.switch(view, &data);
    if !query.is_empty() {
        // As SPM's `downgrade foo`: straight to foo's versions.
        if view == View::Downgrade && data.older.contains_key(query) {
            app.pick_version(query, &data);
        } else {
            app.query = query.to_string();
            app.refilter();
        }
    }
    // NATIVE_TUI_DUMP=WxH[:view[:query]] renders one frame as text, for checking the layout
    // (with NATIVE_TUI_MENU set, the removal menu open over it).
    if let Ok(spec) = std::env::var("NATIVE_TUI_DUMP") {
        let mut parts = spec.splitn(3, ':');
        let (w, h) = parts.next().and_then(|d| d.split_once('x')).and_then(|(w, h)| Some((w.parse().ok()?, h.parse().ok()?))).unwrap_or((120, 40));
        if let Some(v) = parts.next().and_then(|v| VIEWS.iter().find(|x| x.title().eq_ignore_ascii_case(v))) {
            app.switch(*v, &data);
        }
        if let Some(q) = parts.next() {
            app.query = q.to_string();
            app.refilter();
        }
        if std::env::var_os("NATIVE_TUI_MENU").is_some() {
            app.menu = Some((0, app.targets()));
        }
        if std::env::var_os("NATIVE_TUI_NOTE").is_some() {
            app.open_note(&data);
        }
        if std::env::var_os("NATIVE_TUI_SANDBOX").is_some() {
            app.ask_sandbox(&data);
        }
        if std::env::var_os("NATIVE_TUI_PERMS").is_some()
            && let Some(i) = app.current().and_then(|r| data.apps.iter().find(|i| i.name == r.name))
        {
            app.perms = Some(apps::Perms::open(i));
        }
        // NATIVE_TUI_FOCUS=n: the box's nth button lit.
        app.focus = std::env::var("NATIVE_TUI_FOCUS").ok().and_then(|n| n.parse().ok()).unwrap_or(0);
        // NATIVE_TUI_HELP=n: the keys popup, scrolled n lines.
        if let Some(n) = std::env::var_os("NATIVE_TUI_HELP") {
            app.help = Some(n.to_string_lossy().parse().unwrap_or(0));
        }
        // NATIVE_TUI_SOURCE=keys: the source viewer, loaded, with these keys pressed in it.
        if let Some(keys) = std::env::var_os("NATIVE_TUI_SOURCE") {
            app.open_source(&data);
            if let Some(s) = &mut app.source {
                s.settle();
                t_keys(s, &keys.to_string_lossy());
            }
        }
        let mut t = ratatui::Terminal::new(ratatui::backend::TestBackend::new(w, h))?;
        t.draw(|f| draw(f, &mut app, &data))?;
        let buf = t.backend().buffer();
        for y in 0..h {
            let line: String = (0..w).map(|x| buf[(x, y)].symbol().to_string()).collect();
            println!("{}", line.trim_end());
        }
        std::mem::forget((app, data));
        return Ok(());
    }
    let mut term = enter();
    let result = (|| -> Result<()> {
        loop {
            if let Some(s) = &mut app.source {
                s.receive();
            }
            term.draw(|f| draw(f, &mut app, &data))?;
            // The viewer is loading: look again shortly, keys or not.
            if app.source.as_ref().is_some_and(|s| s.waiting()) && !event::poll(std::time::Duration::from_millis(100))? {
                continue;
            }
            let (mut code, modifiers, clicked) = match event::read()? {
                Event::Key(KeyEvent { code, modifiers, kind: KeyEventKind::Press | KeyEventKind::Repeat, .. }) => (code, modifiers, false),
                Event::Mouse(m) => match mouse(&mut app, &data, m) {
                    Some(c) => (c, KeyModifiers::NONE, true),
                    None => continue,
                },
                _ => continue,
            };
            app.status = None;
            // A box's buttons: ←/→ move between them, Enter presses the lit one.
            if !clicked && app.source.is_none() && !app.hit.buttons.is_empty() {
                let n = app.hit.buttons.len();
                match code {
                    KeyCode::Left | KeyCode::BackTab => {
                        app.focus = (app.focus + n - 1) % n;
                        continue;
                    }
                    KeyCode::Right => {
                        app.focus = (app.focus + 1) % n;
                        continue;
                    }
                    KeyCode::Tab if app.confirm.is_some() => {
                        app.focus = (app.focus + 1) % n;
                        continue;
                    }
                    KeyCode::Enter => code = app.hit.buttons[app.focus.min(n - 1)].1,
                    _ => {}
                }
            }
            let ctrl = modifiers.contains(KeyModifiers::CONTROL);
            let alt = modifiers.contains(KeyModifiers::ALT);
            let shift = modifiers.contains(KeyModifiers::SHIFT);
            // Commands to run outside, and whether to wait for Enter after.
            let mut action: Option<(Vec<Vec<String>>, bool)> = None;
            match code {
                KeyCode::Char('c') if ctrl => return Ok(()),
                _ if app.source.is_some() => {
                    if app.source.as_mut().is_some_and(|s| s.key(code, modifiers)) {
                        app.source = None;
                    }
                }
                // The removal menu and the note box take the keys while open.
                _ if app.menu.is_some() => action = menu_key(&mut app, code),
                _ if app.note.is_some() => action = note_key(&mut app, code),
                _ if app.mark.is_some() => match code {
                    KeyCode::Enter | KeyCode::Char('y') => {
                        let (to_dep, to_explicit): (Vec<_>, Vec<_>) = app.mark.take().unwrap_or_default().into_iter().partition(|(_, explicit)| *explicit);
                        let mut cmds = vec![];
                        if !to_dep.is_empty() {
                            cmds.push([vec!["mark".to_string(), "--dep".into()], to_dep.into_iter().map(|(n, _)| n).collect()].concat());
                        }
                        if !to_explicit.is_empty() {
                            cmds.push([vec!["mark".to_string(), "--explicit".into()], to_explicit.into_iter().map(|(n, _)| n).collect()].concat());
                        }
                        if !cmds.is_empty() {
                            action = Some((cmds, false));
                        }
                    }
                    KeyCode::Esc | KeyCode::Char('q') | KeyCode::Char('n') => app.mark = None,
                    _ => {}
                },
                _ if app.confirm.is_some() => match code {
                    KeyCode::Enter | KeyCode::Char('y') => {
                        if let Some(c) = app.confirm.take() {
                            if !c.known {
                                app.then_perms = Some(c.name.clone());
                            }
                            action = Some((sandbox_cmds(&data, &c.name, &c.name), true));
                        }
                    }
                    KeyCode::Esc | KeyCode::Char('q') | KeyCode::Char('n') => app.confirm = None,
                    _ => {}
                },
                _ if app.perms.is_some() => {
                    if let Some(cmds) = app.perms.as_mut().and_then(|p| p.key(code, ctrl)) {
                        app.perms = None;
                        if !cmds.is_empty() {
                            action = Some((cmds, false));
                        }
                    }
                }
                _ if app.help.is_some() => help_key(&mut app, code),
                KeyCode::Char('?') | KeyCode::F(1) if !ctrl && !alt => app.help = Some(0),
                KeyCode::Char('n') if ctrl => app.open_note(&data),
                KeyCode::Char('p') if ctrl => app.open_source(&data),
                KeyCode::Esc if app.versions_of.is_some() && app.query.is_empty() => {
                    let at = app.versions_of.clone();
                    app.switch(View::Downgrade, &data);
                    if let Some(i) = at.and_then(|n| app.shown.iter().position(|&i| app.rows[i].name == n)) {
                        app.state.select(Some(i));
                    }
                }
                KeyCode::Esc if app.query.is_empty() && app.marked.is_empty() => return Ok(()),
                KeyCode::Esc => {
                    app.query.clear();
                    app.marked.clear();
                    app.refilter();
                }
                KeyCode::Char('u') if ctrl => {
                    app.query.clear();
                    app.refilter();
                }
                // As SPM: Alt+[ widens the details, Alt+] narrows them, 10 at a time, kept.
                KeyCode::Char('[') if alt => {
                    app.preview_pct = (app.preview_pct + 10).min(90);
                    save_width(app.preview_pct);
                }
                KeyCode::Char(']') if alt => {
                    app.preview_pct = app.preview_pct.saturating_sub(10).max(10);
                    save_width(app.preview_pct);
                }
                KeyCode::Char('s') if ctrl && matches!(app.view, View::Install | View::Remove) => app.ask_sandbox(&data),
                KeyCode::Char('o') if ctrl && app.view == View::Apps => {
                    if let Some(i) = app.current().and_then(|r| data.apps.iter().find(|i| i.name == r.name && i.installed())) {
                        // Its own session: it outlives the TUI and its terminal.
                        let _ = std::process::Command::new("setsid")
                            .args(["-f", "native", "run", &i.name])
                            .stdin(std::process::Stdio::null())
                            .stdout(std::process::Stdio::null())
                            .stderr(std::process::Stdio::null())
                            .status();
                    }
                }
                KeyCode::Char('d') if ctrl && app.view == View::Apps => {
                    if let Some(r) = app.current().filter(|r| r.installed) {
                        action = Some((vec![vec!["unsandbox".into(), r.name.clone()]], true));
                    }
                }
                KeyCode::Delete if app.view == View::Apps => {
                    if let Some(r) = app.current().filter(|r| r.installed) {
                        action = Some((vec![vec!["unsandbox".into(), "--delete".into(), r.name.clone()]], true));
                    }
                }
                // Keep the distro's binary (forge never builds it), or let forge build it
                // again. Not installed yet: only flagged here, Enter installs it so.
                KeyCode::Char('b') if ctrl && matches!(app.view, View::Install | View::Remove) => {
                    let (mut on, mut off) = (vec![], vec![]);
                    for n in app.targets() {
                        let installed = data.installed.iter().any(|p| p.name == n);
                        if !installed && !data.cfg.is_prebuilt(&n) {
                            // Only a distro has binaries to keep (the AUR has none).
                            if data.repo.iter().any(|sp| sp.pkg.name == n && data.cfg.is_upstream(&sp.repo)) && !app.prebuilt.remove(&n) {
                                app.prebuilt.insert(n);
                            }
                        } else if data.cfg.is_prebuilt(&n) {
                            off.push(n)
                        } else {
                            on.push(n)
                        }
                    }
                    let mut cmds = vec![];
                    if !on.is_empty() {
                        cmds.push([vec!["prebuilt".to_string()], on].concat());
                    }
                    if !off.is_empty() {
                        cmds.push([vec!["unprebuilt".to_string()], off].concat());
                    }
                    if !cmds.is_empty() {
                        action = Some((cmds, false));
                    }
                }
                KeyCode::Char('z') if ctrl && app.view == View::History => action = Some((vec![vec!["undo".into()]], true)),
                KeyCode::Char('r') if ctrl => action = Some((vec![vec!["refresh".into(), "--quiet".into()]], false)),
                // As SPM's package menu: flip why it's installed (explicit ↔ dependency).
                KeyCode::Char('e') if ctrl && app.view == View::Remove => {
                    let pkgs: Vec<(String, bool)> = app.targets().into_iter().filter_map(|n| data.installed.iter().find(|p| p.name == n).map(|p| (n, p.explicit))).collect();
                    if !pkgs.is_empty() {
                        app.mark = Some(pkgs);
                    }
                }
                KeyCode::Char(c) if !ctrl && !alt => {
                    app.query.push(c);
                    app.refilter();
                }
                KeyCode::Backspace => {
                    app.query.pop();
                    app.refilter();
                }
                // As fzf: Shift scrolls the details, plain keys move the list.
                KeyCode::Down if shift => app.preview_scroll = app.preview_scroll.saturating_add(1),
                KeyCode::Up if shift => app.preview_scroll = app.preview_scroll.saturating_sub(1),
                KeyCode::PageDown if shift => app.preview_scroll = app.preview_scroll.saturating_add(10),
                KeyCode::PageUp if shift => app.preview_scroll = app.preview_scroll.saturating_sub(10),
                KeyCode::Down => app.step(1),
                KeyCode::Up => app.step(-1),
                KeyCode::PageDown => app.step(app.page as isize),
                KeyCode::PageUp => app.step(-(app.page as isize)),
                KeyCode::Home => app.state.select(if app.shown.is_empty() { None } else { Some(0) }),
                KeyCode::End => app.state.select(app.shown.len().checked_sub(1)),
                KeyCode::Right | KeyCode::Left => {
                    let i = VIEWS.iter().position(|v| *v == app.view).unwrap_or(0) as isize;
                    let n = VIEWS.len() as isize;
                    let next = if code == KeyCode::Right { (i + 1) % n } else { (i - 1 + n) % n };
                    app.switch(VIEWS[next as usize], &data);
                }
                KeyCode::Tab => {
                    if matches!(app.view, View::Install | View::Remove | View::Orphans)
                        && let Some(r) = app.current()
                    {
                        let name = r.name.clone();
                        if !app.marked.remove(&name) {
                            app.marked.insert(name);
                        }
                        app.step(1);
                    }
                }
                KeyCode::Enter => {
                    let t = app.targets();
                    action = match app.view {
                        // Something newer than the last update: update first, so it
                        // goes in against the libraries it was built with.
                        View::Install if !t.is_empty() => {
                            // Flagged with Ctrl+B: the distro's binaries, kept that way.
                            let (pre, t): (Vec<String>, Vec<String>) = t.into_iter().partition(|n| app.prebuilt.contains(n));
                            let pre_install = (!pre.is_empty()).then(|| [vec!["install".to_string(), "--prebuilt".into()], pre].concat());
                            let install = [vec!["install".to_string()], t.clone()].concat();
                            let aur: Vec<String> = t.iter().filter(|n| data.aur.contains_key(*n)).cloned().collect();
                            let mut cmds: Vec<Vec<String>> = pre_install.into_iter().collect();
                            if !aur.is_empty() {
                                // forge takes it in (with what it needs), builds it, then it's
                                // installed from forge after an update brings the new lists.
                                let add = [vec!["forge".to_string(), "add".into(), "--wait".into(), "--from".into(), "aur".into()], aur.clone()].concat();
                                let build = [vec!["forge".to_string(), "build".into(), "--wait".into()], aur].concat();
                                cmds.extend([add, build, vec!["update".into()], install]);
                            } else if t.iter().any(|n| data.is_new(n)) {
                                cmds.extend([vec!["update".into()], install]);
                            } else if !t.is_empty() {
                                cmds.push(install);
                            }
                            app.prebuilt.clear();
                            Some((cmds, true))
                        }
                        View::Remove | View::Orphans if !t.is_empty() => {
                            app.menu = Some((0, t));
                            None
                        }
                        View::Updates if !data.updates.is_empty() => Some((vec![vec!["update".into()]], true)),
                        View::Apps => match app.current().and_then(|r| data.apps.iter().find(|i| i.name == r.name)) {
                            Some(i) if i.installed() => {
                                app.perms = Some(apps::Perms::open(i));
                                None
                            }
                            Some(i) => Some((sandbox_cmds(&data, &i.name, &i.app.package), true)),
                            None => None,
                        },
                        View::Downgrade => match (&app.versions_of, app.current()) {
                            (Some(n), Some(r)) => Some((vec![vec!["downgrade".to_string(), n.clone(), r.version.clone()]], true)),
                            (None, Some(r)) => {
                                let n = r.name.clone();
                                app.pick_version(&n, &data);
                                None
                            }
                            _ => None,
                        },
                        _ => None,
                    };
                }
                _ => {}
            }
            if let Some((cmds, pause)) = action {
                // Nothing to read and nothing asked: done in place, the screen stays.
                let quiet = !pause && cmds.iter().all(|c| matches!(c[0].as_str(), "note" | "mark" | "allow" | "deny" | "reset" | "refresh"));
                let inside = if quiet {
                    app.status = Some((if cmds[0][0] == "refresh" { "looking for updates…" } else { "saving…" }.to_string(), false));
                    term.draw(|f| draw(f, &mut app, &data))?;
                    run_inside(&cmds)
                } else {
                    None
                };
                match inside {
                    Some(r) => app.status = r.err().map(|e| (e, true)),
                    None => {
                        app.status = None;
                        run_outside(&cmds, pause)?;
                        term = enter();
                    }
                }
                data = Data::load(cli)?;
                if app.versions_of.is_some() {
                    app.switch(View::Downgrade, &data);
                } else {
                    app.marked.clear();
                    app.reload(&data);
                }
                // Just sandboxed with plain settings: straight to its permissions.
                if let Some(n) = app.then_perms.take()
                    && let Some(i) = data.apps.iter().find(|i| i.name == n && i.installed())
                {
                    app.switch(View::Apps, &data);
                    if let Some(at) = app.shown.iter().position(|&r| app.rows[r].name == n) {
                        app.state.select(Some(at));
                    }
                    app.perms = Some(apps::Perms::open(i));
                }
            }
        }
    })();
    leave();
    // Freeing every row and package takes longer than exiting does.
    std::mem::forget((app, data));
    result
}

/// Keys for the dumped viewer, `>`/`<` for ↓/↑ and `/term/` a search: ">>/install/" shows the third file, found.
fn t_keys(s: &mut source::Source, keys: &str) {
    let mut chars = keys.chars();
    while let Some(c) = chars.next() {
        if c == '>' || c == '<' {
            s.key(if c == '>' { KeyCode::Down } else { KeyCode::Up }, KeyModifiers::NONE);
        } else if c == '/' {
            s.key(KeyCode::Char('/'), KeyModifiers::NONE);
            for q in chars.by_ref().take_while(|&q| q != '/') {
                s.key(KeyCode::Char(q), KeyModifiers::NONE);
            }
            s.key(KeyCode::Enter, KeyModifiers::NONE);
        } else {
            s.key(KeyCode::Char(c), KeyModifiers::NONE);
        }
        s.settle();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn closer_names_score_better() {
        let s = |n| score(n, "firefox");
        assert!(s("firefox") < s("firefoxpwa"));
        assert_eq!(s("firefoxpwa"), s("firefox-esr"));
        assert!(s("firefox-esr") < s("librewolf-firefox"));
        assert!(s("librewolf-firefox") < s("fiorefox"));
        assert_eq!(score("thunderbird", "firefox"), None);
        assert_eq!(score("anything", ""), Some(0));
    }

    #[test]
    fn wraps_on_words() {
        assert_eq!(wrap("one two three four", 9), vec!["one two", "three", "four"]);
        assert_eq!(wrap("", 5), vec![String::new()]);
        assert_eq!(wrap("abcdefghij", 4), vec!["abcd", "efgh", "ij"]);
    }

    fn render_help(w: u16, h: u16, scroll: u16) -> (Vec<String>, u16) {
        let mut t = ratatui::Terminal::new(ratatui::backend::TestBackend::new(w, h)).unwrap();
        let mut max = 0;
        t.draw(|f| max = help(f, f.area(), &help_rows(), scroll)).unwrap();
        let buf = t.backend().buffer();
        ((0..h).map(|y| (0..w).map(|x| buf[(x, y)].symbol().to_string()).collect()).collect(), max)
    }

    #[test]
    fn help_wraps_instead_of_cutting_and_scrolls() {
        // Narrow: the long free text wraps, its last words still on screen somewhere once scrolled.
        let (_, max) = render_help(50, 20, 0);
        assert!(max > 0);
        let (lines, _) = render_help(50, 20, u16::MAX);
        let all = lines.join("\n");
        assert!(all.contains("100% · j/k scroll · Esc close"));
        assert!(all.contains("Ctrl+Z"));
        // Tall enough: no scrolling, no percentage.
        let (lines, max) = render_help(120, 80, 0);
        assert_eq!(max, 0);
        let all = lines.join("\n");
        assert!(all.contains(" j/k scroll · Esc close ") && !all.contains('%'));
        assert!(all.contains("right click marks it."));
    }
}
