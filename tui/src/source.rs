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

enum Body {
    Text(String),
    Binary(u64),
    /// Fetched only when it's first looked at.
    Later,
    Loading,
    Failed(String),
}

struct Entry {
    name: String,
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

pub struct Source {
    pkg: String,
    /// The tree's name for it, once forge answered.
    base: String,
    head: Vec<Span<'static>>,
    entries: Vec<Entry>,
    sel: usize,
    scroll: u16,
    /// Scroll to the end at the next frame (a log's end is what matters).
    to_end: bool,
    list_offset: usize,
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

/// The origin's bookkeeping, not part of the recipe: .SRCINFO (which only
/// repeats the PKGBUILD), licences of the packaging, CI files, signing keys.
fn bookkeeping(name: &str) -> bool {
    matches!(name, ".SRCINFO" | "REUSE.toml" | "LICENSE" | ".gitignore" | "README.md" | ".nvchecker.toml")
        || ["LICENSES/", ".artixlinux/", "keys/", ".SRCINFO"].iter().any(|p| name.starts_with(p))
}

/// PKGBUILD, ORIGIN, forge's own trim, patches, the other files, bookkeeping last.
fn rank(name: &str) -> (u8, String) {
    let lower = name.to_lowercase();
    let r = match name {
        "PKGBUILD" => 0,
        "ORIGIN" => 1,
        "forge-trim.patch" => 2,
        _ if bookkeeping(name) => 5,
        _ if lower.ends_with(".patch") || lower.ends_with(".diff") => 3,
        _ => 4,
    };
    (r, lower)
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

impl Source {
    /// Start loading `pkg`'s files: from the AUR when `aur` (its package base) is
    /// given, else from forge's tree; `missing` is said when the tree doesn't have it.
    pub fn open(pkg: &str, aur: Option<String>, missing: String) -> Source {
        let (tx, rx) = channel();
        let t = tx.clone();
        let name = pkg.to_string();
        let head;
        match aur {
            Some(base) => {
                head = vec![
                    Span::styled(pkg.to_string(), Style::new().fg(FROST).add_modifier(Modifier::BOLD)),
                    Span::styled("  AUR", Style::new().fg(PURPLE)),
                    Span::styled(if base != pkg { format!(" ({base})") } else { String::new() }, Style::new().fg(DIM)),
                    Span::styled("  not in forge yet: what forge would build", Style::new().fg(DIM)),
                ];
                std::thread::spawn(move || {
                    let _ = t.send(Msg::Aur(native_core::aur::files(&base).map_err(|e| format!("{e:#}"))));
                });
            }
            None => {
                head = vec![Span::styled(pkg.to_string(), Style::new().fg(FROST).add_modifier(Modifier::BOLD))];
                std::thread::spawn(move || {
                    let r = forge(&["show", &name, "--json"]).and_then(|s| serde_json::from_str(&s).map_err(|e| format!("forge answered something else: {e}")));
                    let _ = t.send(Msg::Forge(r));
                });
            }
        }
        Source {
            pkg: pkg.to_string(),
            base: pkg.to_string(),
            head,
            entries: vec![],
            sel: 0,
            scroll: 0,
            to_end: false,
            list_offset: 0,
            hscroll: 0,
            wrap: false,
            typing: None,
            found: String::new(),
            msg: Some(("loading…".into(), DIM)),
            missing,
            tx,
            rx,
            waiting: 1,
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
                    self.entries = files.into_iter().map(|(name, text)| Entry { kind: kind_of(&name), name, body: Body::Text(text), about: None }).collect();
                    self.msg = None;
                }
                Msg::Aur(Err(e)) => self.msg = Some((e, RED)),
                Msg::OriginDiff(r) => {
                    if let Some(e) = self.entries.iter_mut().find(|e| e.name == "origin changes") {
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

    /// Wait for the first answer (for rendering one frame as text).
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
        let mut head = vec![
            Span::styled(self.pkg.clone(), Style::new().fg(FROST).add_modifier(Modifier::BOLD)),
            Span::raw(" "),
            Span::styled(s(&v["version"]), Style::new().fg(SNOW).add_modifier(Modifier::BOLD)),
        ];
        if self.base != self.pkg {
            head.push(Span::styled(format!(" ({})", self.base), Style::new().fg(DIM)));
        }
        let mut facts: Vec<(String, Color)> = vec![(format!("from {}", s(&o["source"])), FROST), (format!("policy {}", s(&o["policy"])), SNOW)];
        if let Some(m) = o["march"].as_str() {
            facts.push((format!("march {m}"), SNOW));
        }
        if o["lto"] == Value::Bool(false) {
            facts.push(("no lto".into(), YELLOW));
        }
        if o["rust_cpu"] == Value::Bool(false) {
            facts.push(("no rust target-cpu".into(), YELLOW));
        }
        if o["stock_flags"] == Value::Bool(true) {
            facts.push(("stock flags".into(), YELLOW));
        }
        if let Some(j) = o["jobs"].as_u64() {
            facts.push((format!("{j} jobs"), SNOW));
        }
        if o["prereleases"] == Value::Bool(true) {
            facts.push(("prereleases".into(), SNOW));
        }
        if let Some(c) = o["local_changes"].as_array().filter(|c| !c.is_empty()) {
            facts.push((format!("changes: {}", c.iter().map(s).collect::<Vec<_>>().join(", ")), PURPLE));
        }
        match st["built"].as_str() {
            Some(b) => facts.push((format!("published {b}"), GREEN)),
            None => facts.push(("not published".into(), YELLOW)),
        }
        if !st["build_failed"].is_null() {
            facts.push(("last build failed".into(), RED));
        }
        if !st["bump_failed"].is_null() {
            facts.push(("last bump failed".into(), RED));
        }
        if !st["held_major"].is_null() {
            facts.push(("major release held".into(), YELLOW));
        }
        if !st["follow_conflict"].is_null() {
            facts.push(("origin change didn't merge".into(), RED));
        }
        for (t, c) in facts {
            head.push(Span::styled("  ·  ", Style::new().fg(BORDER)));
            head.push(Span::styled(t, Style::new().fg(c)));
        }
        self.head = head;
        let mut files: Vec<&Value> = v["files"].as_array().map(|a| a.iter().collect()).unwrap_or_default();
        files.sort_by_key(|f| rank(f["name"].as_str().unwrap_or_default()));
        self.entries = files
            .into_iter()
            .map(|f| {
                let name = s(&f["name"]);
                let body = match f["text"].as_str() {
                    Some(t) => Body::Text(t.to_string()),
                    None => Body::Binary(f["size"].as_u64().unwrap_or(0)),
                };
                Entry { kind: kind_of(&name), name, body, about: None }
            })
            .collect();
        // forge's own entries after the recipe, before the bookkeeping.
        let mut rest = self.entries.split_off(self.entries.iter().position(|e| bookkeeping(&e.name)).unwrap_or(self.entries.len()));
        let source = s(&o["source"]);
        if source != "local" && !source.is_empty() {
            self.entries.push(Entry { name: "origin changes".into(), kind: Kind::Diff, body: Body::Later, about: Some(format!("what {source} changed in its recipe since forge last took it")) });
        }
        if let Some(log) = v["log"].as_object() {
            let tail = log.get("tail").and_then(|t| t.as_str()).unwrap_or_default().to_string();
            let total = log.get("lines").and_then(|n| n.as_u64()).unwrap_or(0);
            let shown = tail.lines().count() as u64;
            let when = log.get("name").and_then(|n| n.as_str()).unwrap_or_default().trim_end_matches(".log").to_string();
            let about = if shown < total { format!("{when} (UTC): the last {shown} of {total} lines") } else { format!("{when} (UTC)") };
            self.entries.push(Entry { name: "build log".into(), kind: Kind::Log, body: Body::Text(tail), about: Some(about) });
        }
        self.entries.append(&mut rest);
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
            let r = forge(&["origin-diff", &base]).map(|out| {
                // forge's first line names the commits; the diff follows.
                match out.split_once('\n') {
                    Some((first, rest)) if !rest.trim().is_empty() => format!("{first}\n{rest}"),
                    _ => out,
                }
            });
            let _ = t.send(Msg::OriginDiff(r));
        });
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
        let n = self.entries.len();
        match code {
            KeyCode::Esc | KeyCode::Char('q') => return true,
            KeyCode::Char('p') if ctrl => return true,
            KeyCode::Tab | KeyCode::Char(']') if n > 0 => self.select((self.sel + 1) % n),
            KeyCode::BackTab | KeyCode::Char('[') if n > 0 => self.select((self.sel + n - 1) % n),
            KeyCode::Char(c @ '1'..='9') => self.select(c as usize - '1' as usize),
            KeyCode::Down | KeyCode::Char('j') => self.scroll_by(1),
            KeyCode::Up | KeyCode::Char('k') => self.scroll_by(-1),
            KeyCode::PageDown | KeyCode::Char(' ') => self.scroll_by(page),
            KeyCode::PageUp => self.scroll_by(-page),
            KeyCode::Char('d') if ctrl => self.scroll_by(page / 2),
            KeyCode::Char('u') if ctrl => self.scroll_by(-page / 2),
            KeyCode::Home | KeyCode::Char('g') => self.scroll = 0,
            KeyCode::End | KeyCode::Char('G') => self.scroll_by(i32::MAX / 2),
            KeyCode::Right | KeyCode::Char('l') if !self.wrap => self.hscroll = self.hscroll.saturating_add(8),
            KeyCode::Left | KeyCode::Char('h') if !self.wrap => self.hscroll = self.hscroll.saturating_sub(8),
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
            MouseEventKind::ScrollDown if in_list => self.select((self.sel + 1).min(self.entries.len().saturating_sub(1))),
            MouseEventKind::ScrollUp if in_list => self.select(self.sel.saturating_sub(1)),
            MouseEventKind::ScrollDown => self.scroll_by(3),
            MouseEventKind::ScrollUp => self.scroll_by(-3),
            MouseEventKind::Down(MouseButton::Left) if in_list => {
                let row = m.row.saturating_sub(self.list_area.y + 1) as usize;
                self.select(self.list_offset + row);
            }
            _ => {}
        }
    }

    pub fn draw(&mut self, f: &mut ratatui::Frame) {
        let area = f.area();
        f.render_widget(Clear, area);
        let [head, body, foot] = Layout::vertical([Constraint::Length(2), Constraint::Min(3), Constraint::Length(1)]).areas(area);
        f.render_widget(Paragraph::new(Line::from([vec![Span::raw(" ")], self.head.clone()].concat())).wrap(Wrap { trim: false }), head);
        let block = |title: String| Block::bordered().border_type(BorderType::Rounded).border_style(Style::new().fg(BORDER)).title(Span::styled(title, Style::new().fg(FROST).add_modifier(Modifier::BOLD)));

        let longest = self.entries.iter().filter(|e| !bookkeeping(&e.name)).map(|e| e.name.chars().count()).max().unwrap_or(10);
        let lw = (longest.max(14) as u16 + 4).min(area.width * 2 / 5);
        let [left, right] = Layout::horizontal([Constraint::Length(lw), Constraint::Min(10)]).areas(body);
        self.list_area = left;
        self.body_area = right;
        let items: Vec<ListItem> = self
            .entries
            .iter()
            .enumerate()
            .map(|(i, e)| {
                let pseudo = matches!(e.name.as_str(), "origin changes" | "build log");
                let color = match e.body {
                    Body::Binary(_) => DIM,
                    _ if pseudo => PURPLE,
                    _ if e.name == "forge-trim.patch" => YELLOW,
                    _ if bookkeeping(&e.name) => DIM,
                    _ => SNOW,
                };
                let num = if i < 9 { format!("{} ", i + 1) } else { "  ".into() };
                ListItem::new(Line::from(vec![Span::styled(num, Style::new().fg(DIM)), Span::styled(e.name.clone(), Style::new().fg(color))]))
            })
            .collect();
        let mut st = ListState::default();
        st.select((!self.entries.is_empty()).then_some(self.sel));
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
                    Body::Text(t) if t.trim().is_empty() => lines.push(Line::styled(if e.name == "origin changes" { "the origin hasn't changed it" } else { "empty" }, Style::new().fg(DIM))),
                    Body::Text(t) => lines.extend(t.lines().map(|l| paint(e.kind, l, &self.found))),
                    Body::Binary(n) => lines.push(Line::styled(format!("not text ({}): not shown", native_core::ui::human(*n)), Style::new().fg(DIM))),
                    Body::Later | Body::Loading => lines.push(Line::styled("asking forge…", Style::new().fg(DIM))),
                    Body::Failed(m) => lines.push(Line::styled(m.clone(), Style::new().fg(RED))),
                }
                let count = self.text().map(|t| format!(" · {} lines ", t.lines().count())).unwrap_or_else(|| " ".into());
                (format!(" {}{count}", e.name), lines)
            }
        };
        let mut p = Paragraph::new(lines).block(block(title)).scroll((self.scroll, self.hscroll));
        if self.wrap || self.entries.is_empty() {
            p = p.wrap(Wrap { trim: false });
        }
        f.render_widget(p, right);

        let footer = match (&self.typing, &self.msg) {
            (Some(q), _) => Line::from(vec![Span::styled(" find › ", Style::new().fg(FROST).add_modifier(Modifier::BOLD)), Span::styled(q.clone(), Style::new().fg(SNOW)), Span::styled("▏", Style::new().fg(FROST)), Span::styled("   Enter find · Esc cancel", Style::new().fg(DIM))]),
            (None, Some((m, c))) if !self.entries.is_empty() => Line::styled(format!(" {m}"), Style::new().fg(*c)),
            _ => Line::styled(format!(" Tab/Shift+Tab or 1-9 file · ↑↓ PgUp/PgDn scroll · ←→ sideways · w wrap{} · / find, n/N again · Esc back", if self.wrap { " (on)" } else { "" }), Style::new().fg(DIM)),
        };
        f.render_widget(Paragraph::new(footer), foot);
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
    fn files_in_order() {
        let mut names = vec![".SRCINFO", "keys/pgp/A.asc", "fix.patch", "ORIGIN", "forge-trim.patch", "PKGBUILD", "a.install", "LICENSES/MIT.txt"];
        names.sort_by_key(|n| rank(n));
        assert_eq!(names, ["PKGBUILD", "ORIGIN", "forge-trim.patch", "fix.patch", "a.install", ".SRCINFO", "keys/pgp/A.asc", "LICENSES/MIT.txt"]);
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
