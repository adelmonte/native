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
    /// The repo its main package came from, and whether it's a binary made
    /// elsewhere: a distro's, or the vendor's own that forge only packaged.
    pub repo: String,
    pub prebuilt: bool,
    pub vendor: bool,
    /// How many of its packages are the distro's binaries.
    pub distro: usize,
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
pub fn load(cfg: &native_core::config::Config) -> Vec<Info> {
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
                    let (version, packages, size, repo, distro) = if on {
                        let pkgs = native_core::db::Db::open(&apps::db_path(name)).and_then(|db| db.packages()).unwrap_or_default();
                        let main = pkgs.iter().find(|p| p.name == app.package);
                        let v = main.map(|p| p.version.clone()).unwrap_or_else(|| "?".into());
                        let distro = pkgs.iter().filter(|p| cfg.is_upstream(&p.repo)).count();
                        (Some(v), pkgs.len(), apps::size(name), main.map(|p| p.repo.clone()).unwrap_or_default(), distro)
                    } else {
                        (None, 0, (0, 0), String::new(), 0)
                    };
                    let vendor = !cfg.is_upstream(&repo) && (app.vendor || app.package.ends_with("-bin"));
                    Some(Info {
                        flatpak: flatpak_has(&app.id),
                        changed: Path::new(apps::SETTINGS).join(format!("{name}.toml")).exists(),
                        name: name.clone(),
                        app,
                        version,
                        packages,
                        size,
                        vendor,
                        prebuilt: vendor || cfg.is_upstream(&repo),
                        repo,
                        distro,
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
        (true, _) if i.prebuilt => ("prebuilt".into(), YELLOW),
        (true, _) => ("forge".into(), FROST),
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
        lines.push(kv_line("status", vec![Span::styled("● sandboxed", Style::new().fg(GREEN).add_modifier(Modifier::BOLD)), Span::styled(format!("  {}", apps::root(&i.name).display()), Style::new().fg(DIM))]));
        lines.push(kv_line("size", vec![Span::raw(native_core::ui::human(i.size.0)), Span::styled(format!("  {} its own, the rest shared with other apps", native_core::ui::human(i.size.1)), Style::new().fg(DIM))]));
        lines.push(kv_line(
            "from",
            if i.prebuilt {
                vec![Span::styled("prebuilt", Style::new().fg(YELLOW)), Span::styled(if i.vendor { "  the vendor's own binary, packaged by forge".to_string() } else { format!("  the distro's binary ({})", i.repo) }, Style::new().fg(DIM))]
            } else {
                vec![Span::styled("forge", Style::new().fg(FROST)), Span::styled("  compiled on your build server", Style::new().fg(DIM))]
            },
        ));
        lines.push(kv_line("packages", vec![Span::raw(i.packages.to_string()), Span::styled(format!("  {} from forge, {} prebuilt", i.packages - i.distro, i.distro), Style::new().fg(DIM))]));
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

    pub fn draw(&mut self, f: &mut ratatui::Frame, focus: usize) -> Vec<(Rect, KeyCode)> {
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
            Some(t) => {
                f.set_cursor_position((inner.x + 13 + t.chars().count() as u16, inner.y + lines.len() as u16));
                lines.push(Line::from(vec![Span::styled(" add folder: ", Style::new().fg(FROST)), Span::styled(t.clone(), Style::new().fg(GREEN))]));
            }
            None => lines.push(Line::styled(" Space toggle · a add a folder · Ctrl+R defaults", Style::new().fg(DIM))),
        }
        let at = Rect::new(inner.x + 1, inner.y + lines.len() as u16, inner.width.saturating_sub(2), 1);
        f.render_widget(Paragraph::new(lines), inner);
        crate::buttons(f, at, &[(if self.adding.is_some() { "Add" } else { "Save" }, KeyCode::Enter), ("Cancel", KeyCode::Esc)], "", focus)
    }
}

/// Why a package may make a poor app, from what it is: no list of packages.
/// `files`: an installed package's files (none for one not installed yet).
pub fn warnings(files: &[String], needed_by: &[&str]) -> Vec<String> {
    let mut w = vec![];
    if !needed_by.is_empty() {
        let some: Vec<&str> = needed_by.iter().take(4).copied().collect();
        w.push(format!(
            "{} other package{} need{} it ({}{}): it stays on the system for them, and the app is a second copy",
            needed_by.len(),
            if needed_by.len() == 1 { "" } else { "s" },
            if needed_by.len() == 1 { "s" } else { "" },
            some.join(", "),
            if needed_by.len() > 4 { ", …" } else { "" }
        ));
    }
    if files.is_empty() {
        return w;
    }
    let has = |p: &str| files.iter().any(|f| f.starts_with(p) && !f.ends_with('/'));
    if !files.iter().any(|f| f.starts_with("usr/share/applications/") && f.ends_with(".desktop")) {
        if has("usr/bin/") {
            w.push("no launcher: probably a command-line tool. Sandboxed, it can't see your files or run your other programs".into());
        } else {
            w.push("no launcher and no programs: probably a library or data, nothing to run".into());
        }
    }
    let system: Vec<&str> = [
        ("usr/lib/systemd/", "services"),
        ("etc/dinit.d/", "services"),
        ("etc/init.d/", "services"),
        ("usr/share/polkit-1/", "polkit rules"),
        ("usr/lib/udev/rules.d/", "udev rules"),
        ("usr/share/dbus-1/system-services/", "system services"),
        ("usr/lib/modules-load.d/", "kernel modules"),
    ]
    .iter()
    .filter(|(p, _)| has(p))
    .map(|(_, what)| *what)
    .collect();
    if !system.is_empty() {
        let mut s = system.clone();
        s.dedup();
        w.push(format!("it hooks into the system ({}): those won't work from a sandbox", s.join(", ")));
    }
    if has("usr/share/xsessions/") || has("usr/share/wayland-sessions/") {
        w.push("it's a desktop session: it can't run sandboxed".into());
    }
    w
}

/// The box that asks before sandboxing a package, with any warnings.
pub struct Confirm {
    pub name: String,
    pub warnings: Vec<String>,
    /// native has settings made for it.
    pub known: bool,
    /// Installed with no launcher: it gets a terminal program's plain settings.
    pub terminal: bool,
    /// Only the AUR has it: forge fetches it first.
    pub aur: bool,
}

impl Confirm {
    pub fn draw(&self, f: &mut ratatui::Frame, focus: usize) -> Vec<(Rect, KeyCode)> {
        let area = f.area();
        let w = 72.min(area.width.saturating_sub(4));
        let text_w = (w as usize).saturating_sub(6);
        let mut lines: Vec<Line> = vec![];
        let say = |lines: &mut Vec<Line>, t: &str, style: Style, lead: &str| {
            for (i, part) in crate::wrap(t, text_w.saturating_sub(lead.chars().count())).into_iter().enumerate() {
                let l = if i == 0 { lead.to_string() } else { " ".repeat(lead.chars().count()) };
                lines.push(Line::styled(format!("{l}{part}"), style));
            }
        };
        let what = if self.known {
            format!("{} moves into its own root with its libraries, using the settings native has for it. Its data stays where Flatpak kept it.", self.name)
        } else if self.terminal {
            format!("{} moves into its own root with its libraries and goes off the system, with what only it needed. It has no launcher, so it's set up as a terminal program and starts with nothing: no display, audio, GPU, network or folders. Its permissions open next so you can grant what it needs.", self.name)
        } else {
            format!("{} moves into its own root with its libraries and goes off the system, with what only it needed. It starts with display, audio and GPU only: no network, no folders. Its permissions open next so you can grant what it needs.", self.name)
        };
        say(&mut lines, &what, Style::new().fg(SNOW), "");
        if self.aur {
            lines.push(Line::raw(""));
            say(&mut lines, "It's from the AUR: forge fetches and packages it first, which takes a few minutes.", Style::new().fg(DIM), "");
        }
        if !self.warnings.is_empty() {
            lines.push(Line::raw(""));
            for wn in &self.warnings {
                say(&mut lines, wn, Style::new().fg(YELLOW), "! ");
            }
        }
        lines.push(Line::raw(""));
        let row = lines.len() as u16;
        lines.push(Line::raw(""));
        let h = (lines.len() as u16 + 4).min(area.height);
        let r = Rect::new(area.x + (area.width - w) / 2, area.y + area.height.saturating_sub(h) / 2, w, h);
        let b = Block::bordered().border_type(BorderType::Rounded).border_style(Style::new().fg(BORDER)).title(Span::styled(format!(" Sandbox {} ", self.name), Style::new().fg(FROST).add_modifier(Modifier::BOLD)));
        let inner = b.inner(r);
        f.render_widget(Clear, r);
        f.render_widget(b, r);
        f.render_widget(Paragraph::new(lines), Rect::new(inner.x + 1, inner.y + 1, inner.width.saturating_sub(2), inner.height.saturating_sub(1)));
        crate::buttons(f, Rect::new(inner.x + 1, inner.y + 1 + row, inner.width.saturating_sub(2), 1), &[(if self.warnings.is_empty() { "Sandbox" } else { "Sandbox anyway" }, KeyCode::Enter), ("Cancel", KeyCode::Esc)], "←/→ choose", focus)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn files(f: &[&str]) -> Vec<String> {
        f.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn a_plain_gui_app_has_no_warnings() {
        assert!(warnings(&files(&["usr/bin/gimp", "usr/share/applications/gimp.desktop"]), &[]).is_empty());
    }

    #[test]
    fn warns_from_what_the_package_is() {
        let w = warnings(&files(&["usr/bin/htop"]), &[]);
        assert!(w[0].contains("command-line"));
        let w = warnings(&files(&["usr/bin/bluetoothctl", "usr/lib/systemd/system/bluetooth.service", "usr/lib/udev/rules.d/69-bluez.rules"]), &["blueman"]);
        assert_eq!(w.len(), 3);
        assert!(w[0].contains("1 other package needs it (blueman)"));
        assert!(w[2].contains("services, udev rules"));
        // Not installed yet: only what's known without its files.
        assert!(warnings(&[], &[]).is_empty());
    }
}
