//! The source viewer (Ctrl+P): a package's PKGBUILD, patches and other
//! files from forge's tree, how forge builds it, its newest build log and
//! what its origin changed since. For an AUR package forge doesn't have
//! yet, the files from the AUR: what forge would build.

use crate::{BLUE, BORDER, DIM, FROST, GREEN, PURPLE, RED, SELECT, SNOW, YELLOW};
use crossterm::event::{KeyCode, KeyModifiers, MouseButton, MouseEvent, MouseEventKind};
use ratatui::layout::{Constraint, Layout, Position, Rect};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, BorderType, Clear, List, ListItem, ListState, Paragraph, Wrap};
use serde_json::Value;
use std::sync::mpsc::{Receiver, Sender, channel};

#[derive(Clone, Copy, PartialEq)]
enum Kind {
    Shell,
    Diff,
    Toml,
    Log,
    Plain,
}

/// The list's sections, in the order shown.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Group {
    Pkgbuild,
    Patches,
    Forge,
    /// The origin's bookkeeping: hidden until asked for.
    Origin,
}

const GROUPS: [Group; 4] = [Group::Pkgbuild, Group::Patches, Group::Forge, Group::Origin];

enum Body {
    Text(String),
    Binary(u64),
    /// Fetched only when it's first looked at.
    Later,
    Loading,
    Failed(String),
}

struct Entry {
    /// What the list calls it.
    label: String,
    group: Group,
    kind: Kind,
    body: Body,
    /// A line shown above the text, about it.
    about: Option<String>,
}

enum Msg {
    Forge(Result<Value, String>),
    Aur(Result<Vec<(String, String)>, String>),
    OriginDiff(Result<String, String>),
}

/// What a row of the list is, for the mouse.
#[derive(Clone, Copy)]
enum Row {
    Entry(usize),
    Toggle,
    Nothing,
}

pub struct Source {
    pkg: String,
    /// The tree's name for it, once forge answered.
    base: String,
    /// Where the PKGBUILD comes from: artix, arch, the AUR…
    origin: String,
    head: Vec<Line<'static>>,
    /// In the order shown.
    entries: Vec<Entry>,
    sel: usize,
    show_origin: bool,
    scroll: u16,
    /// Scroll to the end at the next frame (a log's end is what matters).
    to_end: bool,
    hscroll: u16,
    wrap: bool,
    /// The search being typed, when the prompt is open.
    typing: Option<String>,
    found: String,
    /// Loading, or why there's nothing to show.
    msg: Option<(String, Color)>,
    /// What to say when forge's tree doesn't have it.
    missing: String,
    tx: Sender<Msg>,
    rx: Receiver<Msg>,
    waiting: usize,
    rows: Vec<Row>,
    list_offset: usize,
    list_area: Rect,
    body_area: Rect,
}

fn kind_of(name: &str) -> Kind {
    let lower = name.to_lowercase();
    if name == "PKGBUILD" || lower.ends_with(".install") || lower.ends_with(".sh") {
        Kind::Shell
    } else if lower.ends_with(".patch") || lower.ends_with(".diff") {
        Kind::Diff
    } else if name == "ORIGIN" || lower.ends_with(".toml") || name == ".SRCINFO" {
        Kind::Toml
    } else {
        Kind::Plain
    }
}

/// The origin's bookkeeping, not part of the PKGBUILD: .SRCINFO (which only
/// repeats the PKGBUILD), licences of the packaging, CI files, signing keys.
fn bookkeeping(name: &str) -> bool {
    matches!(name, ".SRCINFO" | "REUSE.toml" | "LICENSE" | ".gitignore" | "README.md") || ["LICENSES/", ".artixlinux/", "keys/"].iter().any(|p| name.starts_with(p))
}

/// A tree file as the list shows it: its section, place in it, name and what it is.
fn entry_for(name: &str, origin: &str, kind: Kind, body: Body) -> (u8, Entry) {
    let lower = name.to_lowercase();
    let e = |group, label: &str, about: Option<String>| Entry { label: label.to_string(), group, kind, body, about };
    match name {
        "PKGBUILD" => (0, e(Group::Pkgbuild, name, None)),
        "ORIGIN" => (0, e(Group::Forge, "build settings", Some("ORIGIN: where the PKGBUILD comes from and how forge builds it".into()))),
        "forge-trim.patch" => (1, e(Group::Forge, "forge's trim", Some(format!("forge-trim.patch: what forge cuts from {origin}'s PKGBUILD, and why")))),
        ".nvchecker.toml" => (2, e(Group::Forge, "release check", Some(".nvchecker.toml: where forge looks for new releases".into()))),
        _ if bookkeeping(name) => (0, e(Group::Origin, name, None)),
        _ if lower.ends_with(".patch") || lower.ends_with(".diff") => (0, e(Group::Patches, name, None)),
        _ => (1, e(Group::Pkgbuild, name, None)),
    }
}

/// The last line of forge's complaint, without the "Error: " it starts with.
fn complaint(stderr: &[u8]) -> String {
    let text = String::from_utf8_lossy(stderr);
    let first = text.lines().find(|l| l.starts_with("Error: ")).or_else(|| text.lines().rfind(|l| !l.trim().is_empty())).unwrap_or("forge failed");
    first.trim_start_matches("Error: ").to_string()
}

fn forge(args: &[&str]) -> Result<String, String> {
    let out = std::process::Command::new("forge").args(args).stdin(std::process::Stdio::null()).output().map_err(|e| format!("could not run forge: {e}"))?;
    if !out.status.success() {
        return Err(complaint(&out.stderr));
    }
    Ok(String::from_utf8_lossy(&out.stdout).into_owned())
}

fn policy_words(p: &str) -> String {
    match p {
        "auto" => "updates by itself".into(),
        "hold-majors" => "major versions wait".into(),
        "manual" => "updated by hand".into(),
        "upstream" => "follows upstream releases".into(),
        "origin" => "follows its origin".into(),
        _ => format!("policy {p}"),
    }
}

fn change_words(c: &str) -> String {
    match c {
        "trim" => "trimmed by forge".into(),
        "rust-target" => "rust target fix".into(),
        _ => format!("changed by forge: {c}"),
    }
}

impl Source {
    /// Start loading `pkg`'s files: from the AUR when `aur` (its package base) is
    /// given, else from forge's tree; `missing` is said when the tree doesn't have it.
    pub fn open(pkg: &str, aur: Option<String>, missing: String) -> Source {
        let (tx, rx) = channel();
        let t = tx.clone();
        let name = pkg.to_string();
        let title = Line::from(Span::styled(pkg.to_string(), Style::new().fg(FROST).add_modifier(Modifier::BOLD)));
        let (head, origin) = match aur {
            Some(base) => {
                let mut facts = vec![Span::styled("PKGBUILD from the AUR", Style::new().fg(PURPLE)), Span::styled("  ·  not in forge yet: this is what forge would build", Style::new().fg(DIM))];
                if base != pkg {
                    facts.insert(0, Span::styled(format!("part of {base}  ·  "), Style::new().fg(DIM)));
                }
                std::thread::spawn(move || {
                    let _ = t.send(Msg::Aur(native_core::aur::files(&base).map_err(|e| format!("{e:#}"))));
                });
                (vec![title, Line::from(facts)], "the AUR".to_string())
            }
            None => {
                std::thread::spawn(move || {
                    let r = forge(&["show", &name, "--json"]).and_then(|s| serde_json::from_str(&s).map_err(|e| format!("forge answered something else: {e}")));
                    let _ = t.send(Msg::Forge(r));
                });
                (vec![title], String::new())
            }
        };
        Source {
            pkg: pkg.to_string(),
            base: pkg.to_string(),
            origin,
            head,
            entries: vec![],
            sel: 0,
            show_origin: false,
            scroll: 0,
            to_end: false,
            hscroll: 0,
            wrap: false,
            typing: None,
            found: String::new(),
            msg: Some(("loading…".into(), DIM)),
            missing,
            tx,
            rx,
            waiting: 1,
            rows: vec![],
            list_offset: 0,
            list_area: Rect::default(),
            body_area: Rect::default(),
        }
    }

    /// Something is still on its way: the caller should look again soon.
    pub fn waiting(&self) -> bool {
        self.waiting > 0
    }

    /// Take in whatever arrived.
    pub fn receive(&mut self) {
        while let Ok(m) = self.rx.try_recv() {
            self.waiting = self.waiting.saturating_sub(1);
            match m {
                Msg::Forge(Ok(v)) => self.from_forge(&v),
                Msg::Forge(Err(e)) => {
                    self.msg = Some(if e.contains("is not in the tree") { (self.missing.clone(), YELLOW) } else { (e, RED) });
                }
                Msg::Aur(Ok(files)) => {
                    let mut es: Vec<(u8, Entry)> = files.into_iter().map(|(name, text)| entry_for(&name, "the AUR", kind_of(&name), Body::Text(text))).collect();
                    es.sort_by_key(|(order, e)| (e.group, *order, e.label.to_lowercase()));
                    self.entries = es.into_iter().map(|(_, e)| e).collect();
                    self.msg = None;
                }
                Msg::Aur(Err(e)) => self.msg = Some((e, RED)),
                Msg::OriginDiff(r) => {
                    if let Some(e) = self.entries.iter_mut().find(|e| e.kind == Kind::Diff && matches!(e.body, Body::Loading)) {
                        e.body = match r {
                            Ok(t) => Body::Text(t),
                            Err(m) => Body::Failed(m),
                        };
                    }
                }
            }
        }
        self.fetch_later();
    }

    /// Wait for what's on its way (for rendering one frame as text).
    pub fn settle(&mut self) {
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(30);
        while self.waiting() && std::time::Instant::now() < deadline {
            std::thread::sleep(std::time::Duration::from_millis(50));
            self.receive();
        }
    }

    fn from_forge(&mut self, v: &Value) {
        let s = |v: &Value| v.as_str().unwrap_or_default().to_string();
        self.base = s(&v["base"]);
        let o = &v["origin"];
        let st = &v["state"];
        let source = s(&o["source"]);
        self.origin = source.clone();
        let mut title = vec![
            Span::styled(self.pkg.clone(), Style::new().fg(FROST).add_modifier(Modifier::BOLD)),
            Span::raw("  "),
            Span::styled(s(&v["version"]), Style::new().fg(SNOW).add_modifier(Modifier::BOLD)),
        ];
        if self.base != self.pkg {
            title.push(Span::styled(format!("  part of {}", self.base), Style::new().fg(DIM)));
        }
        let mut facts: Vec<(String, Color)> = vec![(if source == "local" { "your own PKGBUILD".into() } else { format!("PKGBUILD from {source}") }, FROST), (policy_words(&s(&o["policy"])), SNOW)];
        if let Some(m) = o["march"].as_str() {
            facts.push((format!("built for {m}"), SNOW));
        }
        if o["lto"] == Value::Bool(false) {
            facts.push(("no LTO".into(), YELLOW));
        }
        if o["rust_cpu"] == Value::Bool(false) {
            facts.push(("no Rust target-cpu".into(), YELLOW));
        }
        if o["stock_flags"] == Value::Bool(true) {
            facts.push(("distro's own flags".into(), YELLOW));
        }
        if let Some(j) = o["jobs"].as_u64() {
            facts.push((format!("{j} jobs"), SNOW));
        }
        if o["prereleases"] == Value::Bool(true) {
            facts.push(("takes pre-releases".into(), SNOW));
        }
        for c in o["local_changes"].as_array().into_iter().flatten() {
            facts.push((change_words(&s(c)), PURPLE));
        }
        match st["built"].as_str() {
            Some(b) if b == s(&v["version"]) => facts.push(("published".into(), GREEN)),
            Some(b) => facts.push((format!("{b} published"), YELLOW)),
            None => facts.push(("not published yet".into(), YELLOW)),
        }
        for (key, what) in [("build_failed", "last build failed"), ("bump_failed", "last update failed"), ("follow_conflict", "origin's change didn't merge")] {
            if !st[key].is_null() {
                facts.push((what.into(), RED));
            }
        }
        if !st["held_major"].is_null() {
            facts.push(("a major release waits".into(), YELLOW));
        }
        let mut line = vec![];
        for (i, (t, c)) in facts.into_iter().enumerate() {
            if i > 0 {
                line.push(Span::styled("  ·  ", Style::new().fg(BORDER)));
            }
            line.push(Span::styled(t, Style::new().fg(c)));
        }
        self.head = vec![Line::from(title), Line::from(line)];

        let mut es: Vec<(u8, Entry)> = v["files"]
            .as_array()
            .into_iter()
            .flatten()
            .map(|f| {
                let name = s(&f["name"]);
                let body = match f["text"].as_str() {
                    Some(t) => Body::Text(t.to_string()),
                    None => Body::Binary(f["size"].as_u64().unwrap_or(0)),
                };
                entry_for(&name, &source, kind_of(&name), body)
            })
            .collect();
        if source != "local" && !source.is_empty() {
            es.push((3, Entry { label: format!("{source}'s new changes"), group: Group::Forge, kind: Kind::Diff, body: Body::Later, about: Some(format!("what {source} changed in its PKGBUILD since forge last took it in")) }));
        }
        if let Some(log) = v["log"].as_object() {
            let tail = log.get("tail").and_then(|t| t.as_str()).unwrap_or_default().to_string();
            let total = log.get("lines").and_then(|n| n.as_u64()).unwrap_or(0);
            let shown = tail.lines().count() as u64;
            let when = log.get("name").and_then(|n| n.as_str()).unwrap_or_default().trim_end_matches(".log").to_string();
            let about = if shown < total { format!("built {when} (UTC): the last {shown} of {total} lines") } else { format!("built {when} (UTC)") };
            es.push((4, Entry { label: "last build log".into(), group: Group::Forge, kind: Kind::Log, body: Body::Text(tail), about: Some(about) }));
        }
        es.sort_by_key(|(order, e)| (e.group, *order, e.label.to_lowercase()));
        self.entries = es.into_iter().map(|(_, e)| e).collect();
        self.msg = None;
    }

    /// Start fetching the selected entry if it's one fetched on demand.
    fn fetch_later(&mut self) {
        let Some(e) = self.entries.get_mut(self.sel) else { return };
        if !matches!(e.body, Body::Later) {
            return;
        }
        e.body = Body::Loading;
        self.waiting += 1;
        let (t, base) = (self.tx.clone(), self.base.clone());
        std::thread::spawn(move || {
            let _ = t.send(Msg::OriginDiff(forge(&["origin-diff", &base])));
        });
    }

    /// The entries the list shows, in order.
    fn visible(&self) -> Vec<usize> {
        (0..self.entries.len()).filter(|&i| self.show_origin || self.entries[i].group != Group::Origin).collect()
    }

    fn select(&mut self, i: usize) {
        if i < self.entries.len() && i != self.sel {
            self.sel = i;
            self.scroll = 0;
            self.hscroll = 0;
            self.to_end = self.entries[i].kind == Kind::Log;
            self.fetch_later();
        }
    }

    /// The file `by` places down (up, when negative) the list.
    fn step(&mut self, by: isize) {
        let vis = self.visible();
        if vis.is_empty() {
            return;
        }
        let at = vis.iter().position(|&i| i == self.sel).unwrap_or(0) as isize;
        let to = (at + by).clamp(0, vis.len() as isize - 1) as usize;
        self.select(vis[to]);
    }

    fn toggle_origin(&mut self) {
        self.show_origin = !self.show_origin;
        if !self.show_origin && self.entries.get(self.sel).is_some_and(|e| e.group == Group::Origin) {
            if let Some(&last) = self.visible().last() {
                self.select(last);
            }
        } else if self.show_origin
            && let Some(first) = self.entries.iter().position(|e| e.group == Group::Origin)
        {
            self.select(first);
        }
    }

    fn origin_heading(&self) -> String {
        if self.origin == "local" { "other files".into() } else { format!("{}'s own files", self.origin) }
    }

    fn text(&self) -> Option<&str> {
        match &self.entries.get(self.sel)?.body {
            Body::Text(t) => Some(t),
            _ => None,
        }
    }

    fn line_count(&self) -> usize {
        self.text().map_or(0, |t| t.lines().count()) + self.entries.get(self.sel).map_or(0, |e| e.about.is_some() as usize * 2)
    }

    fn scroll_by(&mut self, by: i32) {
        let page = self.body_area.height.saturating_sub(2) as i32;
        let max = if self.wrap { self.line_count() as i32 } else { (self.line_count() as i32 - page).max(0) };
        self.scroll = (self.scroll as i32 + by).clamp(0, max.max(0)) as u16;
    }

    /// Scroll to the next (or previous) line with the search in it.
    fn find(&mut self, forward: bool) {
        if self.found.is_empty() {
            return;
        }
        let q = self.found.to_lowercase();
        let skip = self.entries.get(self.sel).map_or(0, |e| e.about.is_some() as usize * 2);
        let Some(text) = self.text() else { return };
        let hits: Vec<usize> = text.lines().enumerate().filter(|(_, l)| l.to_lowercase().contains(&q)).map(|(i, _)| i + skip).collect();
        let at = self.scroll as usize + 2;
        let next = if forward { hits.iter().find(|&&i| i > at).or(hits.first()) } else { hits.iter().rev().find(|&&i| i < at).or(hits.last()) };
        match next {
            Some(&i) => {
                self.msg = None;
                self.scroll = i.saturating_sub(2) as u16;
            }
            None => self.msg = Some((format!("no \"{}\" here", self.found), YELLOW)),
        }
    }

    /// A key. True when the viewer closes.
    pub fn key(&mut self, code: KeyCode, mods: KeyModifiers) -> bool {
        let ctrl = mods.contains(KeyModifiers::CONTROL);
        let shift = mods.contains(KeyModifiers::SHIFT);
        if let Some(q) = &mut self.typing {
            match code {
                KeyCode::Esc => self.typing = None,
                KeyCode::Enter => {
                    self.found = std::mem::take(q);
                    self.typing = None;
                    self.find(true);
                }
                KeyCode::Backspace => {
                    q.pop();
                }
                KeyCode::Char(c) if !ctrl => q.push(c),
                _ => {}
            }
            return false;
        }
        let page = self.body_area.height.saturating_sub(3) as i32;
        match code {
            KeyCode::Esc | KeyCode::Char('q') => return true,
            KeyCode::Char('p') if ctrl => return true,
            // As the browser: plain arrows move the list, Shift scrolls the text.
            KeyCode::Down if shift => self.scroll_by(1),
            KeyCode::Up if shift => self.scroll_by(-1),
            KeyCode::Down | KeyCode::Tab => self.step(1),
            KeyCode::Up | KeyCode::BackTab => self.step(-1),
            KeyCode::Char('j') => self.scroll_by(1),
            KeyCode::Char('k') => self.scroll_by(-1),
            KeyCode::PageDown | KeyCode::Char(' ') => self.scroll_by(page),
            KeyCode::PageUp => self.scroll_by(-page),
            KeyCode::Char('d') if ctrl => self.scroll_by(page / 2),
            KeyCode::Char('u') if ctrl => self.scroll_by(-page / 2),
            KeyCode::Home | KeyCode::Char('g') => self.scroll = 0,
            KeyCode::End | KeyCode::Char('G') => self.scroll_by(i32::MAX / 2),
            KeyCode::Right | KeyCode::Char('l') if !self.wrap => self.hscroll = self.hscroll.saturating_add(8),
            KeyCode::Left | KeyCode::Char('h') if !self.wrap => self.hscroll = self.hscroll.saturating_sub(8),
            KeyCode::Char('a') => self.toggle_origin(),
            KeyCode::Char('w') => {
                self.wrap = !self.wrap;
                self.hscroll = 0;
            }
            KeyCode::Char('/') => self.typing = Some(String::new()),
            KeyCode::Char('n') => self.find(true),
            KeyCode::Char('N') => self.find(false),
            _ => {}
        }
        false
    }

    /// The wheel scrolls what it's over; a click on a file shows it.
    pub fn mouse(&mut self, m: MouseEvent) {
        let at = Position::new(m.column, m.row);
        let in_list = self.list_area.contains(at);
        match m.kind {
            MouseEventKind::ScrollDown if in_list => self.step(1),
            MouseEventKind::ScrollUp if in_list => self.step(-1),
            MouseEventKind::ScrollDown => self.scroll_by(3),
            MouseEventKind::ScrollUp => self.scroll_by(-3),
            MouseEventKind::Down(MouseButton::Left) if in_list => {
                let row = self.list_offset + m.row.saturating_sub(self.list_area.y + 1) as usize;
                match self.rows.get(row) {
                    Some(Row::Entry(i)) => self.select(*i),
                    Some(Row::Toggle) => self.toggle_origin(),
                    _ => {}
                }
            }
            _ => {}
        }
    }

    pub fn draw(&mut self, f: &mut ratatui::Frame) {
        let area = f.area();
        f.render_widget(Clear, area);
        let [head, body, foot] = Layout::vertical([Constraint::Length(3), Constraint::Min(3), Constraint::Length(1)]).areas(area);
        let pad = |l: &Line<'static>| Line::from([vec![Span::raw(" ")], l.spans.clone()].concat());
        f.render_widget(Paragraph::new(self.head.iter().map(pad).collect::<Vec<_>>()), head);
        let block = |title: String| Block::bordered().border_type(BorderType::Rounded).border_style(Style::new().fg(BORDER)).title(Span::styled(title, Style::new().fg(FROST).add_modifier(Modifier::BOLD)));

        // The list: a heading per section, the origin's bookkeeping folded away.
        let mut items: Vec<ListItem> = vec![];
        self.rows.clear();
        let mut selected = None;
        for g in GROUPS {
            let members: Vec<usize> = (0..self.entries.len()).filter(|&i| self.entries[i].group == g).collect();
            if members.is_empty() {
                continue;
            }
            if !items.is_empty() {
                items.push(ListItem::new(""));
                self.rows.push(Row::Nothing);
            }
            let heading = match g {
                Group::Pkgbuild => "PKGBUILD".to_string(),
                Group::Patches => format!("Patches ({})", members.len()),
                Group::Forge => "forge".to_string(),
                Group::Origin => format!("{} {} ({}) · a", if self.show_origin { "▾" } else { "▸" }, self.origin_heading(), members.len()),
            };
            let hs = if g == Group::Origin { Style::new().fg(DIM) } else { Style::new().fg(FROST).add_modifier(Modifier::BOLD) };
            items.push(ListItem::new(Line::styled(heading, hs)));
            self.rows.push(if g == Group::Origin { Row::Toggle } else { Row::Nothing });
            if g == Group::Origin && !self.show_origin {
                continue;
            }
            for i in members {
                let e = &self.entries[i];
                let color = match e.body {
                    Body::Binary(_) => DIM,
                    _ if g == Group::Origin => DIM,
                    _ => SNOW,
                };
                if i == self.sel {
                    selected = Some(items.len());
                }
                items.push(ListItem::new(Line::from(vec![Span::raw("  "), Span::styled(e.label.clone(), Style::new().fg(color))])));
                self.rows.push(Row::Entry(i));
            }
        }
        let longest = self.entries.iter().filter(|e| e.group != Group::Origin).map(|e| e.label.chars().count()).max().unwrap_or(10);
        let lw = (longest.max(self.origin_heading().chars().count() + 8).max(14) as u16 + 5).min(area.width * 2 / 5);
        let [left, right] = Layout::horizontal([Constraint::Length(lw), Constraint::Min(10)]).areas(body);
        self.list_area = left;
        self.body_area = right;
        let mut st = ListState::default();
        st.select(selected);
        f.render_stateful_widget(List::new(items).block(block(" Files ".into())).highlight_style(Style::new().bg(SELECT).add_modifier(Modifier::BOLD)), left, &mut st);
        self.list_offset = st.offset();
        if std::mem::take(&mut self.to_end) {
            self.scroll_by(i32::MAX / 2);
        }

        let (title, lines) = match (&self.msg, self.entries.get(self.sel)) {
            (Some((m, c)), None) => (" Source ".to_string(), vec![Line::styled(m.clone(), Style::new().fg(*c))]),
            (_, None) => (" Source ".to_string(), vec![Line::styled("nothing here", Style::new().fg(DIM))]),
            (_, Some(e)) => {
                let mut lines = vec![];
                if let Some(a) = &e.about {
                    lines.push(Line::styled(a.clone(), Style::new().fg(DIM).add_modifier(Modifier::ITALIC)));
                    lines.push(Line::raw(""));
                }
                match &e.body {
                    Body::Text(t) if t.trim().is_empty() => lines.push(Line::styled("empty", Style::new().fg(DIM))),
                    Body::Text(t) => lines.extend(t.lines().map(|l| paint(e.kind, l, &self.found))),
                    Body::Binary(n) => lines.push(Line::styled(format!("not text ({}): not shown", native_core::ui::human(*n)), Style::new().fg(DIM))),
                    Body::Later | Body::Loading => lines.push(Line::styled("asking forge…", Style::new().fg(DIM))),
                    Body::Failed(m) => lines.push(Line::styled(m.clone(), Style::new().fg(RED))),
                }
                let count = self.text().map(|t| format!(" · {} lines ", t.lines().count())).unwrap_or_else(|| " ".into());
                (format!(" {}{count}", e.label), lines)
            }
        };
        let mut p = Paragraph::new(lines).block(block(title)).scroll((self.scroll, self.hscroll));
        if self.wrap || self.entries.is_empty() {
            p = p.wrap(Wrap { trim: false });
        }
        f.render_widget(p, right);

        let footer = match (&self.typing, &self.msg) {
            (Some(q), _) => Line::from(vec![Span::styled(" find › ", Style::new().fg(FROST).add_modifier(Modifier::BOLD)), Span::styled(q.clone(), Style::new().fg(SNOW)), Span::styled("   Enter find · Esc cancel", Style::new().fg(DIM))]),
            (None, Some((m, c))) if !self.entries.is_empty() => Line::styled(format!(" {m}"), Style::new().fg(*c)),
            _ => Line::styled(
                format!(" ↑↓ file · Shift+↑↓ PgUp/PgDn scroll · ←→ sideways · w wrap{} · / find, n/N next · a {} · Esc back", if self.wrap { " (on)" } else { "" }, self.origin_heading()),
                Style::new().fg(DIM),
            ),
        };
        f.render_widget(Paragraph::new(footer), foot);
        if let Some(q) = &self.typing {
            f.set_cursor_position((foot.x + 8 + q.chars().count() as u16, foot.y));
        }
    }
}

/// One line of a file, coloured for what kind of file it is, with the search marked.
fn paint(kind: Kind, raw: &str, find: &str) -> Line<'static> {
    let line = raw.replace('\t', "    ");
    let trimmed = line.trim_start();
    let key_len = |sep: &str| -> Option<usize> {
        let i = line.find(sep)?;
        let key = line[..i].trim_end_matches('+').trim();
        (!key.is_empty() && key.chars().all(|c| c.is_alphanumeric() || c == '_')).then_some(i + sep.len())
    };
    let plain = Style::new().fg(SNOW);
    let segs: Vec<(String, Style)> = match kind {
        Kind::Shell if trimmed.starts_with('#') => vec![(line.clone(), Style::new().fg(DIM))],
        Kind::Shell if !line.starts_with(' ') && line.contains("()") && line.split("()").next().is_some_and(|n| n.chars().all(|c| c.is_alphanumeric() || c == '_' || c == '-')) => {
            vec![(line.clone(), Style::new().fg(BLUE).add_modifier(Modifier::BOLD))]
        }
        Kind::Shell if !line.starts_with(' ') && key_len("=").is_some() => {
            let k = key_len("=").unwrap_or(0);
            vec![(line[..k].to_string(), Style::new().fg(FROST)), (line[k..].to_string(), plain)]
        }
        Kind::Toml if trimmed.starts_with('#') => vec![(line.clone(), Style::new().fg(DIM))],
        Kind::Toml if key_len(" = ").is_some() => {
            let k = key_len(" = ").unwrap_or(0);
            vec![(line[..k].to_string(), Style::new().fg(FROST)), (line[k..].to_string(), plain)]
        }
        Kind::Diff if line.starts_with("+++") || line.starts_with("---") || line.starts_with("diff ") || line.starts_with("index ") => vec![(line.clone(), Style::new().fg(FROST).add_modifier(Modifier::BOLD))],
        Kind::Diff if line.starts_with("@@") => vec![(line.clone(), Style::new().fg(PURPLE))],
        Kind::Diff if line.starts_with('+') => vec![(line.clone(), Style::new().fg(GREEN))],
        Kind::Diff if line.starts_with('-') => vec![(line.clone(), Style::new().fg(RED))],
        Kind::Diff if line.starts_with(' ') => vec![(line.clone(), Style::new().fg(DIM))],
        Kind::Log => {
            let l = line.to_lowercase();
            let style = if l.contains("error") || l.contains("failed") || l.contains("fatal") {
                Style::new().fg(RED)
            } else if l.contains("warning") {
                Style::new().fg(YELLOW)
            } else if line.starts_with("==>") {
                Style::new().fg(FROST).add_modifier(Modifier::BOLD)
            } else if trimmed.starts_with("->") {
                Style::new().fg(BLUE)
            } else {
                plain
            };
            vec![(line.clone(), style)]
        }
        _ => vec![(line.clone(), plain)],
    };
    if find.is_empty() {
        return Line::from(segs.into_iter().map(|(t, s)| Span::styled(t, s)).collect::<Vec<_>>());
    }
    let q = find.to_lowercase();
    let mark = Style::new().fg(Color::Rgb(0x2e, 0x34, 0x40)).bg(YELLOW);
    let mut spans = vec![];
    for (t, s) in segs {
        // Lowercasing can change byte lengths; mark only where it doesn't.
        let lower = t.to_lowercase();
        if lower.len() != t.len() {
            spans.push(Span::styled(t, s));
            continue;
        }
        let mut at = 0;
        while let Some(i) = lower[at..].find(&q) {
            let (a, b) = (at + i, at + i + q.len());
            if a > at {
                spans.push(Span::styled(t[at..a].to_string(), s));
            }
            spans.push(Span::styled(t[a..b].to_string(), mark));
            at = b;
        }
        if at < t.len() {
            spans.push(Span::styled(t[at..].to_string(), s));
        }
    }
    Line::from(spans)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn files_in_sections() {
        let mut es: Vec<(u8, Entry)> = [".SRCINFO", "keys/pgp/A.asc", "fix.patch", "ORIGIN", "forge-trim.patch", "PKGBUILD", "a.install", ".nvchecker.toml"]
            .iter()
            .map(|n| entry_for(n, "artix", kind_of(n), Body::Text(String::new())))
            .collect();
        es.sort_by_key(|(order, e)| (e.group, *order, e.label.to_lowercase()));
        let labels: Vec<&str> = es.iter().map(|(_, e)| e.label.as_str()).collect();
        assert_eq!(labels, ["PKGBUILD", "a.install", "fix.patch", "build settings", "forge's trim", "release check", ".SRCINFO", "keys/pgp/A.asc"]);
    }

    #[test]
    fn search_marks_split_spans() {
        let l = paint(Kind::Plain, "make install DESTDIR", "install");
        let texts: Vec<&str> = l.spans.iter().map(|s| s.content.as_ref()).collect();
        assert_eq!(texts, ["make ", "install", " DESTDIR"]);
    }

    #[test]
    fn complaint_is_forges_error() {
        assert_eq!(complaint(b"Error: 'x' is not in the tree\nError: forge on h failed (exit status: 1)\n"), "'x' is not in the tree");
    }
}
