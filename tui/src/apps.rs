//! The Apps view: sandboxed apps, the ones native has settings for that
//! could be, and the permissions box (Flatseal's job) over an app.

use crate::{BORDER, DIM, FROST, GREEN, RED, SELECT, SNOW, YELLOW, kv_line, kv_words, plain};
use crossterm::event::KeyCode;
use native_core::apps;
use ratatui::layout::Rect;
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span, Text};
use ratatui::widgets::{Block, BorderType, Clear, Paragraph};
use std::path::{Path, PathBuf};

pub struct Info {
    pub name: String,
    pub app: apps::App,
    /// Its main package's version, when installed.
    pub version: Option<String>,
    pub packages: usize,
    /// Everything in its root, and what only it has.
    pub size: (u64, u64),
    /// Flatpak still has it installed.
    pub flatpak: bool,
    /// Your changes to its permissions are in /etc/native/apps.
    pub changed: bool,
}

impl Info {
    pub fn installed(&self) -> bool {
        self.version.is_some()
    }
}

fn home() -> PathBuf {
    PathBuf::from(std::env::var_os("HOME").unwrap_or_default())
}

fn flatpak_has(id: &str) -> bool {
    [PathBuf::from("/var/lib/flatpak/app"), home().join(".local/share/flatpak/app")].iter().any(|d| d.join(id).exists())
}

/// The installed apps, then the ones native has defaults for, by name.
pub fn load() -> Vec<Info> {
    let installed = apps::list();
    let mut names = installed.clone();
    for e in std::fs::read_dir(apps::DEFAULTS).into_iter().flatten().flatten() {
        let f = e.file_name().to_string_lossy().into_owned();
        if let Some(n) = f.strip_suffix(".toml")
            && n != "global"
            && !names.iter().any(|x| x == n)
        {
            names.push(n.to_string());
        }
    }
    std::thread::scope(|s| {
        let parts: Vec<_> = names
            .iter()
            .map(|name| {
                let on = installed.contains(name);
                s.spawn(move || {
                    let app = apps::load(name).ok()?;
                    let (version, packages, size) = if on {
                        let pkgs = native_core::db::Db::open(&apps::db_path(name)).and_then(|db| db.packages()).unwrap_or_default();
                        let v = pkgs.iter().find(|p| p.name == app.package).map(|p| p.version.clone()).unwrap_or_else(|| "?".into());
                        (Some(v), pkgs.len(), apps::size(name))
                    } else {
                        (None, 0, (0, 0))
                    };
                    Some(Info {
                        flatpak: flatpak_has(&app.id),
                        changed: Path::new(apps::SETTINGS).join(format!("{name}.toml")).exists(),
                        name: name.clone(),
                        app,
                        version,
                        packages,
                        size,
                    })
                })
            })
            .collect();
        let mut v: Vec<Info> = parts.into_iter().filter_map(|p| p.join().ok().flatten()).collect();
        v.sort_by(|a, b| (!a.installed(), &a.name).cmp(&(!b.installed(), &b.name)));
        v
    })
}

/// The list's row for an app: what to show after its version.
pub fn extra(i: &Info) -> (String, Color) {
    match (i.installed(), i.flatpak) {
        (true, _) => ("sandboxed".into(), GREEN),
        (false, true) => ("flatpak".into(), YELLOW),
        (false, false) => ("available".into(), DIM),
    }
}

pub fn desc(i: &Info) -> String {
    if i.installed() { format!("{} · {}", i.app.id, native_core::ui::human(i.size.0)) } else { i.app.id.clone() }
}

const SWITCHES: [(&str, &str); 5] = [
    ("wayland", "the screen (the compositor)"),
    ("audio", "sound: PipeWire, PulseAudio"),
    ("gpu", "the graphics card"),
    ("network", "the internet and the local network"),
    ("camera", "cameras"),
];

const LISTS: [(&str, &str); 6] = [
    ("files", "folders it sees (:ro read-only)"),
    ("persistent", "folders kept in its data"),
    ("devices", "devices"),
    ("dbus", "session services it may talk to"),
    ("dbus_own", "names it may own"),
    ("system_dbus", "system services"),
];

fn switch(a: &apps::Allow, perm: &str) -> bool {
    match perm {
        "wayland" => a.wayland,
        "audio" => a.audio,
        "gpu" => a.gpu,
        "network" => a.network,
        "camera" => a.camera,
        _ => false,
    }
}

fn list<'a>(a: &'a apps::Allow, perm: &str) -> &'a [String] {
    match perm {
        "files" => &a.files,
        "persistent" => &a.persistent,
        "devices" => &a.devices,
        "dbus" => &a.dbus,
        "dbus_own" => &a.dbus_own,
        "system_dbus" => &a.system_dbus,
        _ => &[],
    }
}

/// The details pane for an app.
pub fn preview(i: &Info, width: usize) -> Text<'static> {
    let mut lines = vec![Line::from(vec![
        Span::styled(i.name.clone(), Style::new().fg(FROST).add_modifier(Modifier::BOLD)),
        Span::raw(" "),
        Span::styled(i.version.clone().unwrap_or_default(), Style::new().fg(SNOW).add_modifier(Modifier::BOLD)),
        Span::raw(" "),
        Span::styled(i.app.id.clone(), Style::new().fg(DIM)),
    ])];
    lines.push(Line::raw(""));
    if i.installed() {
        lines.push(kv_line("status", vec![Span::styled("● sandboxed", Style::new().fg(GREEN).add_modifier(Modifier::BOLD)), Span::styled(format!("  in {}", apps::root(&i.name).display()), Style::new().fg(DIM))]));
        lines.push(kv_line("size", vec![Span::raw(native_core::ui::human(i.size.0)), Span::styled(format!("  {} its own, the rest shared · {} packages", native_core::ui::human(i.size.1), i.packages), Style::new().fg(DIM))]));
    } else {
        lines.push(kv_line("status", vec![Span::styled("○ not sandboxed", Style::new().fg(YELLOW).add_modifier(Modifier::BOLD)), Span::styled("  Enter sandboxes it", Style::new().fg(DIM))]));
    }
    if i.flatpak {
        let note = if i.installed() { "  still installed too: flatpak uninstall it (without --delete-data)" } else { "  installed; sandboxing it keeps its data" };
        lines.push(kv_line("flatpak", vec![Span::styled("yes", Style::new().fg(YELLOW)), Span::styled(note, Style::new().fg(DIM))]));
    }
    lines.push(kv_line("package", vec![Span::raw(i.app.package.clone())]));
    let data = i.app.data(&home());
    let exists = data.exists();
    lines.push(kv_line("data", vec![Span::raw(data.display().to_string()), Span::styled(if exists { "" } else { "  (not made yet)" }, Style::new().fg(DIM))]));
    if !i.app.command.is_empty() {
        lines.push(kv_line("runs", vec![Span::raw(i.app.command.join(" "))]));
    }
    lines.push(kv_line("permissions", vec![Span::styled(if i.changed { "changed from the defaults" } else { "the defaults" }, Style::new().fg(if i.changed { YELLOW } else { DIM }))]));
    lines.push(Line::raw(""));
    let a = &i.app.allow;
    for (p, d) in SWITCHES {
        let on = switch(a, p);
        lines.push(kv_line(p, vec![Span::styled(if on { "✓ " } else { "✗ " }, Style::new().fg(if on { GREEN } else { RED })), Span::styled(d, Style::new().fg(DIM))]));
    }
    for (p, _) in LISTS {
        kv_words(&mut lines, p, plain(list(a, p), SNOW), width);
    }
    kv_words(&mut lines, "with", plain(&i.app.with, DIM), width);
    if !i.app.env.is_empty() {
        let env: Vec<String> = i.app.env.iter().map(|(k, v)| format!("{k}={v}")).collect();
        kv_words(&mut lines, "env", plain(&env, DIM), width);
    }
    lines.push(Line::raw(""));
    lines.push(Line::styled(if i.installed() { "Enter permissions · Ctrl+O open · Ctrl+D back on the system · Del delete" } else { "Enter sandbox it" }, Style::new().fg(DIM)));
    Text::from(lines)
}

/// One row of the permissions box.
struct Row {
    perm: &'static str,
    value: Option<String>,
    on: bool,
    was: bool,
}

/// The permissions box over an app, Flatseal's job: switches and list
/// entries toggled in place, saved together.
pub struct Perms {
    pub app: String,
    rows: Vec<Row>,
    sel: usize,
    /// A folder being typed in, when adding one.
    adding: Option<String>,
    pub area: Rect,
    /// The first row on screen.
    top: usize,
}

impl Perms {
    pub fn open(i: &Info) -> Perms {
        let a = &i.app.allow;
        let mut rows: Vec<Row> = SWITCHES.iter().map(|(p, _)| Row { perm: p, value: None, on: switch(a, p), was: switch(a, p) }).collect();
        for (p, _) in LISTS {
            rows.extend(list(a, p).iter().map(|v| Row { perm: p, value: Some(v.clone()), on: true, was: true }));
        }
        Perms { app: i.name.clone(), rows, sel: 0, adding: None, area: Rect::default(), top: 0 }
    }

    /// The commands that save the changes.
    fn commands(&self) -> Vec<Vec<String>> {
        self.rows
            .iter()
            .filter(|r| r.on != r.was)
            .map(|r| {
                let mut c = vec![if r.on { "allow" } else { "deny" }.to_string(), self.app.clone(), r.perm.to_string()];
                c.extend(r.value.clone());
                c
            })
            .collect()
    }

    /// A key in the box. `Some(commands)` closes it, running them (none: cancelled).
    pub fn key(&mut self, code: KeyCode, ctrl: bool) -> Option<Vec<Vec<String>>> {
        if let Some(text) = &mut self.adding {
            match code {
                KeyCode::Esc => self.adding = None,
                KeyCode::Backspace => {
                    text.pop();
                }
                KeyCode::Char(c) => text.push(c),
                KeyCode::Enter => {
                    let v = text.trim().to_string();
                    self.adding = None;
                    if !v.is_empty() {
                        self.rows.push(Row { perm: "files", value: Some(v), on: true, was: false });
                        self.sel = self.rows.len() - 1;
                    }
                }
                _ => {}
            }
            return None;
        }
        let n = self.rows.len();
        match code {
            KeyCode::Esc | KeyCode::Char('q') => return Some(vec![]),
            KeyCode::Char('r') if ctrl => return Some(vec![vec!["reset".into(), self.app.clone()]]),
            KeyCode::Enter | KeyCode::Char('s') => return Some(self.commands()),
            KeyCode::Up | KeyCode::Char('k') => self.sel = (self.sel + n - 1) % n,
            KeyCode::Down | KeyCode::Char('j') => self.sel = (self.sel + 1) % n,
            KeyCode::Char(' ') | KeyCode::Tab => {
                if let Some(r) = self.rows.get_mut(self.sel) {
                    r.on = !r.on;
                }
            }
            KeyCode::Char('a') => self.adding = Some("~/".into()),
            _ => {}
        }
        None
    }

    /// A click on a row toggles it.
    pub fn click(&mut self, row: u16) {
        let i = self.top + row.saturating_sub(self.area.y) as usize;
        if row >= self.area.y && row < self.area.bottom() && i < self.rows.len() {
            self.sel = i;
            self.rows[i].on = !self.rows[i].on;
        }
    }

    pub fn draw(&mut self, f: &mut ratatui::Frame) {
        let area = f.area();
        let pw = self.rows.iter().filter_map(|r| r.value.as_ref()).map(|v| v.chars().count()).max().unwrap_or(0);
        let w = (pw.max(34) as u16 + 22).min(area.width.saturating_sub(4));
        let h = (self.rows.len() as u16 + 6).min(area.height);
        let r = Rect::new(area.x + (area.width - w) / 2, area.y + area.height.saturating_sub(h) / 2, w, h);
        let b = Block::bordered().border_type(BorderType::Rounded).border_style(Style::new().fg(BORDER)).title(Span::styled(format!(" {} permissions ", self.app), Style::new().fg(FROST).add_modifier(Modifier::BOLD)));
        let inner = b.inner(r);
        f.render_widget(Clear, r);
        f.render_widget(b, r);
        let room = inner.height.saturating_sub(3) as usize;
        let top = self.sel.saturating_sub(room.saturating_sub(1));
        let mut lines = vec![];
        for (i, row) in self.rows.iter().enumerate().skip(top).take(room) {
            let style = if i == self.sel { Style::new().bg(SELECT) } else { Style::new() };
            let mark = if row.on { Span::styled(" ✓ ", style.fg(GREEN).add_modifier(Modifier::BOLD)) } else { Span::styled(" ✗ ", style.fg(RED)) };
            let what = match &row.value {
                Some(v) => format!("{:<12}{v}", row.perm),
                None => format!("{:<12}{}", row.perm, SWITCHES.iter().find(|(p, _)| *p == row.perm).map(|(_, d)| *d).unwrap_or("")),
            };
            let changed = if row.on != row.was { "*" } else { " " };
            let wd = (inner.width as usize).saturating_sub(5);
            let what: String = what.chars().take(wd).collect();
            lines.push(Line::from(vec![mark, Span::styled(format!("{what:<wd$}"), style.fg(SNOW)), Span::styled(changed, style.fg(YELLOW))]));
        }
        self.area = Rect::new(inner.x, inner.y, inner.width, lines.len() as u16);
        self.top = top;
        lines.push(Line::raw(""));
        match &self.adding {
            Some(t) => lines.push(Line::from(vec![Span::styled(" add folder: ", Style::new().fg(FROST)), Span::styled(t.clone(), Style::new().fg(GREEN)), Span::styled("▏", Style::new().fg(FROST))])),
            None => lines.push(Line::styled(" Space toggle · a add a folder · Ctrl+R defaults", Style::new().fg(DIM))),
        }
        lines.push(Line::styled(if self.adding.is_some() { " Enter add · Esc cancel" } else { " Enter save · Esc cancel" }, Style::new().fg(DIM)));
        f.render_widget(Paragraph::new(lines), inner);
    }
}
