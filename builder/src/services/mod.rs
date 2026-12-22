//! Services for every init, from one file each. A package ships init-sv
//! service files (usr/lib/supervisor/<name>.toml); what dinit, OpenRC, runit
//! and s6 (and systemd, where it's asked for) need to run the same service is
//! made from them when it's packed.
//! What an init can't do is named in a comment in the file made for it.

mod dinit;
mod openrc;
mod runit;
mod s6;
pub mod shell;
mod systemd;

use anyhow::{Context, Result, bail};
use std::collections::{BTreeMap, BTreeSet};
use std::os::unix::fs::PermissionsExt;
use std::path::Path;

/// The ones files are made for unless the settings say otherwise.
pub const INITS: [&str; 4] = ["dinit", "openrc", "runit", "s6"];

/// The ones files can be made for.
pub const KNOWN: [&str; 5] = ["dinit", "openrc", "runit", "s6", "systemd"];

/// Every setting an init-sv service file can have.
pub const KEYS: [&str; 39] = [
    "description", "type", "run", "stop", "pidfile", "needs", "wants", "after", "restart", "restart-delay", "restart-limit", "ready", "start-timeout", "stop-timeout", "stop-signal", "user", "group",
    "working-dir", "env", "env-file", "log", "max-open-files", "max-processes", "nice", "login-line", "console", "stop-children", "provides", "give-up-codes", "restart-delay-max", "watchdog",
    "reload-signal", "memory-max", "cpu-weight", "out-of-memory", "listen", "on-demand", "listen-mode", "listen-group",
];

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Kind {
    Daemon,
    Oneshot,
    Forking,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Restart {
    OnFailure,
    Always,
    Never,
}

#[derive(Debug, Clone, PartialEq)]
pub enum Ready {
    Started,
    Notify,
    Fd(i64),
    File(String),
    /// Run through init-sv's dbus-ready: ready once it owns this name.
    Bus(String),
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Log {
    Syslog,
    File,
    Console,
    None,
}

#[derive(Debug, Clone)]
pub struct Service {
    pub name: String,
    /// One of a user's own services, not the system's.
    pub user_mode: bool,
    /// Where it was read from, for the comment on top.
    pub from: String,
    /// The settings as written: what a note is about.
    pub given: toml::Table,
    pub description: String,
    pub kind: Kind,
    pub run: Option<Vec<String>>,
    pub stop: Option<Vec<String>>,
    pub pidfile: Option<String>,
    pub needs: Vec<String>,
    pub wants: Vec<String>,
    pub after: Vec<String>,
    pub provides: Vec<String>,
    pub restart: Restart,
    pub restart_delay: f64,
    pub restart_delay_max: f64,
    pub restart_limit: i64,
    pub give_up_codes: Vec<i64>,
    pub ready: Ready,
    pub start_timeout: f64,
    pub stop_timeout: f64,
    /// Without SIG: "TERM", or a number.
    pub stop_signal: String,
    pub reload_signal: Option<String>,
    pub user: Option<String>,
    pub group: Option<String>,
    pub working_dir: Option<String>,
    pub env: Vec<(String, String)>,
    pub env_file: Option<String>,
    pub log: Log,
    pub max_open_files: Option<i64>,
    pub max_processes: Option<i64>,
    pub nice: Option<i64>,
    pub login_line: Option<String>,
    pub console: bool,
    pub stop_children: bool,
    pub memory_max: Option<u64>,
    pub cpu_weight: Option<i64>,
    pub watchdog: f64,
    pub out_of_memory_continue: bool,
    pub listen: Vec<String>,
    pub on_demand: bool,
    pub listen_mode: Option<String>,
    pub listen_group: Option<String>,
}

const SIGNALS: [(&str, i64); 22] = [
    ("HUP", 1), ("INT", 2), ("QUIT", 3), ("ILL", 4), ("TRAP", 5), ("ABRT", 6), ("BUS", 7), ("FPE", 8), ("KILL", 9), ("USR1", 10), ("SEGV", 11), ("USR2", 12), ("PIPE", 13), ("ALRM", 14), ("TERM", 15),
    ("CHLD", 17), ("CONT", 18), ("STOP", 19), ("TSTP", 20), ("WINCH", 28), ("PWR", 30), ("SYS", 31),
];

fn signal(s: &str) -> Option<String> {
    if let Ok(n) = s.parse::<i64>() {
        return (1..=64).contains(&n).then(|| SIGNALS.iter().find(|(_, v)| *v == n).map_or(n.to_string(), |(k, _)| k.to_string()));
    }
    let up = s.to_ascii_uppercase();
    let bare = up.strip_prefix("SIG").unwrap_or(&up);
    SIGNALS.iter().find(|(k, _)| *k == bare).map(|(k, _)| k.to_string())
}

/// init-sv's rule for names, which are also file names here.
fn valid_name(n: &str) -> bool {
    n != "system" && !n.is_empty() && n.len() <= 200 && !n.starts_with('.') && n.chars().all(|c| c.is_ascii_alphanumeric() || "-_.@".contains(c)) && n.matches('@').count() <= 1
}

/// A command line in words, split as init-sv does: quotes and backslashes,
/// no variables or globs.
fn split(line: &str) -> Result<Vec<String>> {
    let (mut words, mut word, mut any) = (vec![], String::new(), false);
    let mut chars = line.chars();
    while let Some(c) = chars.next() {
        match c {
            ' ' | '\t' | '\n' => {
                if std::mem::take(&mut any) {
                    words.push(std::mem::take(&mut word));
                }
                continue;
            }
            '\'' => loop {
                match chars.next() {
                    Some('\'') => break,
                    Some(c) => word.push(c),
                    None => bail!("a ' quote is never closed"),
                }
            },
            '"' => loop {
                match chars.next() {
                    Some('"') => break,
                    Some('\\') => match chars.next() {
                        Some(c @ ('"' | '\\')) => word.push(c),
                        Some(c) => word.extend(['\\', c]),
                        None => bail!("a \" quote is never closed"),
                    },
                    Some(c) => word.push(c),
                    None => bail!("a \" quote is never closed"),
                }
            },
            '\\' => match chars.next() {
                Some(c) => word.push(c),
                None => bail!("a backslash at the end"),
            },
            c => word.push(c),
        }
        any = true;
    }
    if any {
        words.push(word);
    }
    Ok(words)
}

/// "512M" in bytes; K, M, G and T are powers of 1024.
fn size(t: &str) -> Option<u64> {
    let t = t.trim();
    let power = "KMGT".find(t.chars().last()?.to_ascii_uppercase());
    let (num, mult) = power.map_or((t, 1u64), |i| (&t[..t.len() - 1], 1 << (10 * (i + 1))));
    num.trim().parse::<f64>().ok().filter(|n| *n > 0.0).map(|n| (n * mult as f64) as u64)
}

/// Read one service file. Its rules are init-sv's: a setting it doesn't know
/// or a value it wouldn't take is an error.
pub fn parse(name: &str, user_mode: bool, from: &str, t: toml::Table) -> Result<Service> {
    if !valid_name(name) {
        bail!("\"{name}\" isn't a service name");
    }
    if let Some(k) = t.keys().find(|k| !KEYS.contains(&k.as_str())) {
        bail!("unknown setting `{k}`");
    }
    let text = |k: &str| -> Result<Option<String>> { t.get(k).map(|v| v.as_str().map(String::from).with_context(|| format!("`{k}` must be a string"))).transpose() };
    let whole = |k: &str| -> Result<Option<i64>> { t.get(k).map(|v| v.as_integer().filter(|n| k == "nice" || *n >= 0).with_context(|| format!("`{k}` must be a whole number"))).transpose() };
    let flag = |k: &str| -> Result<Option<bool>> { t.get(k).map(|v| v.as_bool().with_context(|| format!("`{k}` must be true or false"))).transpose() };
    let secs = |k: &str, default: f64| -> Result<f64> {
        let Some(v) = t.get(k) else { return Ok(default) };
        v.as_float().or_else(|| v.as_integer().map(|n| n as f64)).filter(|n| (0.0..=604800.0).contains(n)).with_context(|| format!("`{k}` must be a number of seconds, 0 or more"))
    };
    let list = |k: &str| -> Result<Vec<String>> {
        let Some(v) = t.get(k) else { return Ok(vec![]) };
        let mut out: Vec<String> = vec![];
        for s in v.as_array().with_context(|| format!("`{k}` must be a list"))? {
            let s = s.as_str().with_context(|| format!("`{k}` must be a list of strings"))?.to_string();
            if !out.contains(&s) {
                out.push(s);
            }
        }
        Ok(out)
    };
    let names = |k: &str| -> Result<Vec<String>> {
        let l = list(k)?;
        // {arg} in a template's list is filled in when an instance starts.
        match l.iter().find(|n| !valid_name(&n.replace("{arg}", "x")) || *n == name) {
            Some(n) => bail!("`{k}` has \"{n}\", which isn't a service it can name"),
            None => Ok(l),
        }
    };
    let choice = |k: &str, all: &[&str]| -> Result<Option<usize>> {
        let Some(v) = text(k)? else { return Ok(None) };
        all.iter().position(|a| *a == v).map(Some).with_context(|| format!("`{k} = \"{v}\"` isn't one of {}", all.join(", ")))
    };
    let command = |k: &str| -> Result<Option<Vec<String>>> {
        let words = match t.get(k) {
            None => return Ok(None),
            Some(toml::Value::String(s)) => split(s).with_context(|| format!("in `{k}`"))?,
            Some(toml::Value::Array(_)) => t[k].as_array().unwrap().iter().map(|w| w.as_str().map(String::from)).collect::<Option<_>>().with_context(|| format!("`{k}` must be a string or a list of strings"))?,
            Some(_) => bail!("`{k}` must be a string or a list of strings"),
        };
        if words.first().is_none_or(|w| w.is_empty()) {
            bail!("`{k}` is empty");
        }
        if words.iter().any(|w| w.contains('\0')) {
            bail!("`{k}` has a NUL byte");
        }
        Ok(Some(words))
    };
    let sig = |k: &str| -> Result<Option<String>> { text(k)?.map(|s| signal(&s).with_context(|| format!("`{k} = \"{s}\"` isn't a signal"))).transpose() };

    let kind = [Kind::Daemon, Kind::Oneshot, Kind::Forking][choice("type", &["daemon", "oneshot", "forking"])?.unwrap_or(0)];
    let mut run = command("run")?;
    let stop = command("stop")?;
    let pidfile = text("pidfile")?;
    if run.is_none() && (kind != Kind::Daemon || stop.is_some()) {
        bail!("there is no `run` command");
    }
    if (kind == Kind::Forking) != pidfile.is_some() {
        bail!("`type = \"forking\"` and `pidfile` go together");
    }
    let mut ready = match text("ready")?.as_deref() {
        None | Some("started") => Ready::Started,
        Some("notify") => Ready::Notify,
        Some(r) => match (r.strip_prefix("fd:").map(|n| n.parse()), r.strip_prefix("file:")) {
            (Some(Ok(n @ 3..=15)), _) => Ready::Fd(n),
            (_, Some(p)) if !p.is_empty() => Ready::File(p.into()),
            _ => bail!("`ready = \"{r}\"` is not understood"),
        },
    };
    if ready != Ready::Started && (kind != Kind::Daemon || run.is_none()) {
        bail!("`ready` only applies to daemons");
    }
    // dbus-ready is a script of init-sv's own package: the others wait for
    // the bus name themselves.
    if let Some(r) = &mut run
        && r.len() > 2
        && r[0] == "/usr/lib/init-sv/dbus-ready"
    {
        ready = Ready::Bus(r[1].clone());
        r.drain(..2);
    }
    let env = match t.get("env") {
        None => vec![],
        Some(e) => e.as_table().and_then(|e| e.iter().map(|(k, v)| Some((k.clone(), v.as_str()?.to_string()))).collect::<Option<Vec<_>>>()).context("`env` must be a table of strings")?,
    };
    if let Some((k, _)) = env.iter().find(|(k, v)| k.is_empty() || k.starts_with('-') || k.contains(['=', '\0']) || v.contains('\0')) {
        bail!("`env` has a variable it can't set, \"{k}\"");
    }
    let nice = whole("nice")?;
    if nice.is_some_and(|n| !(-20..=19).contains(&n)) {
        bail!("`nice` must be between -20 and 19");
    }
    let memory_max = match t.get("memory-max") {
        None => None,
        Some(v) => Some(v.as_integer().map(|n| n as u64).or_else(|| size(v.as_str()?)).context("`memory-max` must be a size like \"512M\"")?),
    };
    let console = flag("console")?.unwrap_or(false);
    let start_timeout = secs("start-timeout", if console { 0.0 } else if kind == Kind::Oneshot { 300.0 } else { 60.0 })?;
    let give_up_codes = match t.get("give-up-codes") {
        None => vec![],
        Some(v) => v.as_array().and_then(|a| a.iter().map(|n| n.as_integer()).collect::<Option<_>>()).context("`give-up-codes` must be a list of numbers")?,
    };
    let restart_delay = secs("restart-delay", 1.0)?;
    let listen = list("listen")?;
    let on_demand = flag("on-demand")?.unwrap_or(false);
    if on_demand && listen.is_empty() {
        bail!("`on-demand` needs `listen`");
    }
    Ok(Service {
        name: name.into(),
        user_mode,
        from: from.into(),
        description: text("description")?.unwrap_or_default().split_whitespace().collect::<Vec<_>>().join(" "),
        kind,
        stop,
        pidfile,
        needs: names("needs")?,
        wants: names("wants")?,
        after: names("after")?,
        provides: names("provides")?,
        restart: match choice("restart", &["on-failure", "always", "never"])? {
            Some(i) => [Restart::OnFailure, Restart::Always, Restart::Never][i],
            None if kind == Kind::Oneshot || run.is_none() => Restart::Never,
            None => Restart::OnFailure,
        },
        run,
        restart_delay,
        restart_delay_max: secs("restart-delay-max", 30.0)?.max(restart_delay),
        restart_limit: whole("restart-limit")?.unwrap_or(5),
        give_up_codes,
        ready,
        start_timeout,
        stop_timeout: secs("stop-timeout", 10.0)?,
        stop_signal: sig("stop-signal")?.unwrap_or("TERM".into()),
        reload_signal: sig("reload-signal")?,
        user: text("user")?,
        group: text("group")?,
        working_dir: text("working-dir")?,
        env,
        env_file: text("env-file")?,
        log: [Log::Syslog, Log::File, Log::Console, Log::None][choice("log", &["syslog", "file", "console", "none"])?.unwrap_or(0)],
        max_open_files: whole("max-open-files")?,
        max_processes: whole("max-processes")?,
        nice,
        login_line: text("login-line")?.map(|l| l.trim_start_matches("/dev/").to_string()),
        console,
        stop_children: flag("stop-children")?.unwrap_or(true),
        memory_max,
        cpu_weight: whole("cpu-weight")?,
        watchdog: secs("watchdog", 0.0)?,
        out_of_memory_continue: choice("out-of-memory", &["stop", "continue"])? == Some(1),
        listen,
        on_demand,
        listen_mode: text("listen-mode")?,
        listen_group: text("listen-group")?,
        given: t,
    })
}

impl Service {
    /// `getty@`: one file for getty@tty1, getty@tty2 and so on.
    pub fn template(&self) -> bool {
        self.name.ends_with('@')
    }

    /// It is the system log itself: its own output can't go there.
    fn is_syslog(&self) -> bool {
        self.name == "syslog" || self.provides.iter().any(|p| p == "syslog")
    }

    /// The comment on top of every file: where it comes from, and what this
    /// init does differently (`notes`: a setting, or setting=value, and how;
    /// one that starts with "for a daemon" isn't about a oneshot). What init-sv
    /// does without being told counts too.
    fn header(&self, notes: &[(&str, &str)]) -> String {
        let mut out = format!("# Made by package-build from {}\n", self.from);
        if !self.description.is_empty() {
            out += &format!("# {}\n", self.description);
        }
        for (k, how) in notes {
            let (key, value) = k.split_once('=').map_or((*k, None), |(k, v)| (k, Some(v)));
            let default = match key {
                _ if self.kind == Kind::Oneshot || self.run.is_none() => None,
                "restart" => Some("on-failure".into()),
                "restart-limit" => Some(5.into()),
                "restart-delay-max" => Some(30.into()),
                "start-timeout" => Some(60.into()),
                "stop-timeout" => Some(10.into()),
                "stop-children" => Some(true.into()),
                "log" => Some(toml::Value::String("syslog".into())),
                _ => None,
            };
            let is_default = !self.given.contains_key(key);
            let Some(given) = self.given.get(key).cloned().or(default) else { continue };
            // dbus-ready's own message isn't one the program sends.
            let about = (self.kind != Kind::Oneshot || !how.starts_with("for a daemon")) && !(key == "ready" && matches!(self.ready, Ready::Bus(_)));
            if about && value.is_none_or(|v| given.as_str().map_or(given.to_string(), String::from).starts_with(v)) {
                let shown = given.to_string().replace('\n', " ");
                let shown = if shown.chars().count() > 60 { "...".into() } else { shown };
                let by_default = if is_default { " (init-sv's default)" } else { "" };
                out += &format!("# {key} = {shown}{by_default}: {how}\n");
            }
        }
        out
    }
}

/// A file to put in the package.
#[derive(Debug, Clone, PartialEq)]
pub struct Made {
    /// Without a leading /.
    pub path: String,
    pub body: Body,
}

#[derive(Debug, Clone, PartialEq)]
pub enum Body {
    File(String),
    Program(String),
    Link(String),
}

fn file(path: impl Into<String>, text: impl Into<String>) -> Made {
    Made { path: path.into(), body: Body::File(text.into()) }
}

fn program(path: impl Into<String>, text: impl Into<String>) -> Made {
    Made { path: path.into(), body: Body::Program(text.into()) }
}

fn link(path: impl Into<String>, to: impl Into<String>) -> Made {
    Made { path: path.into(), body: Body::Link(to.into()) }
}

/// What `init` needs to run `s`. `with` has the services shipped with it:
/// only those can be needed outright, any other may not be installed.
pub fn make(init: &str, s: &Service, with: &BTreeSet<String>) -> Result<Vec<Made>> {
    Ok(match init {
        "dinit" => dinit::make(s, with),
        "openrc" => openrc::make(s),
        "runit" => runit::make(s),
        "s6" => s6::make(s, with),
        "systemd" => systemd::make(s, with),
        other => bail!("service_inits: there is no {other}; there is {}", KNOWN.join(", ")),
    })
}

/// Seconds as an init's file has them: 1, 0.5.
fn number(n: f64) -> String {
    format!("{n}")
}

/// The service files under `dir`, a package's files: the system's and the
/// users' own, with the overrides (<name>.d/*.toml) the package has for them.
pub fn read(dir: &Path) -> Result<Vec<Service>> {
    let mut out = vec![];
    for (at, user_mode) in [("usr/lib/supervisor", false), ("etc/supervisor", false), ("usr/lib/supervisor/user", true), ("etc/supervisor/user", true)] {
        let Ok(rd) = std::fs::read_dir(dir.join(at)) else { continue };
        let mut found: Vec<_> = rd.flatten().map(|e| e.path()).filter(|p| p.extension().is_some_and(|x| x == "toml") && p.is_file()).collect();
        found.sort();
        for p in found {
            let name = p.file_stem().unwrap_or_default().to_string_lossy().to_string();
            // system.toml has init-sv's own settings.
            if name == "system" || out.iter().any(|s: &Service| s.name == name && s.user_mode == user_mode) {
                continue;
            }
            out.push(read_one(&p, &name, user_mode, &format!("/{at}/{name}.toml"))?);
        }
    }
    Ok(out)
}

pub fn read_one(p: &Path, name: &str, user_mode: bool, from: &str) -> Result<Service> {
    let table = |p: &Path| -> Result<toml::Table> { std::fs::read_to_string(p)?.parse::<toml::Table>().map_err(|e| anyhow::anyhow!("{}", e.to_string().trim())) };
    let mut t = table(p).with_context(|| format!("the service file {from}"))?;
    let mut over: Vec<_> = std::fs::read_dir(p.with_extension("d")).into_iter().flatten().flatten().map(|e| e.path()).filter(|p| p.extension().is_some_and(|x| x == "toml")).collect();
    over.sort();
    for o in over {
        t.extend(table(&o).with_context(|| format!("the service file {}", o.display()))?);
    }
    parse(name, user_mode, from, t).with_context(|| format!("the service file {from}"))
}

/// Make the files for `inits` in a package's files. One the package already
/// has is left as it is. Returns the new ones under etc: config files, so
/// that changes to them last.
pub fn add(dir: &Path, inits: &[String]) -> Result<Vec<String>> {
    let all = read(dir)?;
    let mut config = vec![];
    for s in &all {
        let with: BTreeSet<String> = all.iter().filter(|o| o.user_mode == s.user_mode).map(|o| o.name.clone()).collect();
        for init in inits {
            if init == "systemd"
                && let Some((own, name)) = systemd::own(dir, s, &with)
            {
                println!("    {}: the package has its own /{own}", s.name);
                write(dir, &name.into_iter().collect::<Vec<_>>())?;
                continue;
            }
            // One of its own for this init, by any file: none of ours mix in.
            let made = make(init, s, &with)?;
            if let Some(m) = made.first().filter(|m| dir.join(&m.path).symlink_metadata().is_ok()) {
                println!("    {}: the package has its own /{}", s.name, m.path);
                continue;
            }
            config.extend(write(dir, &made)?);
        }
    }
    Ok(config)
}

fn write(dir: &Path, made: &[Made]) -> Result<Vec<String>> {
    let mut config = vec![];
    for m in made {
        let to = dir.join(&m.path);
        if to.symlink_metadata().is_ok() {
            continue;
        }
        std::fs::create_dir_all(to.parent().unwrap())?;
        let (text, mode) = match &m.body {
            Body::Link(target) => {
                std::os::unix::fs::symlink(target, &to)?;
                continue;
            }
            Body::File(t) => (t, 0o644),
            Body::Program(t) => (t, 0o755),
        };
        std::fs::write(&to, text).with_context(|| format!("writing {}", to.display()))?;
        std::fs::set_permissions(&to, std::fs::Permissions::from_mode(mode))?;
        if m.path.starts_with("etc/") {
            config.push(m.path.clone());
        }
    }
    Ok(config)
}

/// `package-build services`: the files for one service file, written under
/// `out` or printed.
pub fn show(path: &Path, out: Option<&Path>, inits: &[String], user_mode: bool) -> Result<()> {
    let name = path.file_stem().unwrap_or_default().to_string_lossy().to_string();
    let user_mode = user_mode || path.parent().is_some_and(|p| p.ends_with("supervisor/user"));
    let s = read_one(path, &name, user_mode, &path.display().to_string())?;
    let mut all: BTreeMap<String, Body> = BTreeMap::new();
    for init in inits {
        let made = make(init, &s, &BTreeSet::new())?;
        if let Some(dir) = out {
            write(dir, &made)?;
        }
        all.extend(made.into_iter().map(|m| (m.path, m.body)));
    }
    for (path, body) in all {
        match (out, body) {
            (Some(dir), _) => println!("{}", dir.join(path).display()),
            (None, Body::Link(to)) => println!("==> /{path} -> {to}\n"),
            (None, Body::File(t) | Body::Program(t)) => println!("==> /{path}\n{t}"),
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests;
