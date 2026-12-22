//! systemd: a unit in usr/lib/systemd/system, and one for its sockets
//! where the service has any.

use super::{Kind, Log, Made, Ready, Restart, Service, file, link, number, shell};
use std::collections::BTreeSet;
use std::path::Path;

#[cfg(test)]
pub const SAME: &[&str] = &[
    "description", "type", "run", "pidfile", "wants", "after", "provides", "restart-delay", "restart-limit", "stop-timeout", "stop-signal", "user", "group", "working-dir", "env", "max-open-files",
    "max-processes", "nice", "login-line", "console", "stop-children", "give-up-codes", "watchdog", "reload-signal", "memory-max", "cpu-weight", "out-of-memory", "listen", "on-demand", "listen-mode",
    "listen-group", "start-timeout",
];

pub const NOTES: &[(&str, &str)] = &[
    ("needs", "one from another package that isn't installed doesn't keep this one from starting"),
    ("stop", "for a daemon, the stop signal follows as soon as the command ends"),
    ("restart=on-failure", "an end by HUP, INT, TERM or PIPE isn't a failure to systemd"),
    ("restart=always", "for a oneshot only after a failure"),
    ("restart-delay-max", "the delay only starts over when the service is started by hand"),
    ("ready=fd:", "bash waits for the message and tells systemd"),
    ("ready=file:", "a shell looks for it"),
    ("env-file", "a line that starts with export is left out, and a backslash takes the next character as it is"),
    ("log=syslog", "in the journal"),
    ("log=file", "in /var/log/<name>.log, or ~/.<name>.log for a user's; it isn't rotated"),
];

pub fn top(user_mode: bool) -> &'static str {
    if user_mode { "usr/lib/systemd/user" } else { "usr/lib/systemd/system" }
}

/// Text for a setting that takes a whole line: only % means something.
fn line(s: &Service, w: &str) -> String {
    let (home, rest) = shell::home(w);
    let rest = rest.replace('%', "%%");
    let rest = if s.template() { rest.replace("{arg}", "%i") } else { rest };
    format!("{}{rest}", if home { "%h" } else { "" })
}

/// A word of a command or of Environment=, which take quotes and C's escapes.
fn word(s: &Service, w: &str) -> String {
    let w = line(s, w);
    if !w.is_empty() && w.chars().all(|c| c.is_ascii_alphanumeric() || "/._:+@=-,%$".contains(c)) {
        return w;
    }
    let mut out = String::from("\"");
    for c in w.chars() {
        match c {
            '"' | '\\' => out.extend(['\\', c]),
            '\n' => out += "\\n",
            '\t' => out += "\\t",
            c if c.is_ascii_control() => out += &format!("\\x{:02x}", c as u32),
            c => out.push(c),
        }
    }
    out + "\""
}

/// `:` keeps systemd from filling in $names.
fn command<S: AsRef<str>>(s: &Service, argv: &[S]) -> String {
    let colon = if argv.iter().any(|w| w.as_ref().contains('$')) { ":" } else { "" };
    format!("{colon}{}", argv.iter().map(|w| word(s, w.as_ref())).collect::<Vec<_>>().join(" "))
}

/// The unit for a name another service needs. None: systemd has done it
/// before any ordinary service starts.
fn unit(s: &Service, n: &str, with: &BTreeSet<String>, wanted: bool) -> Option<String> {
    if !with.contains(n) {
        match n {
            // A user's units can't name the system's.
            "network" | "udev-settle" | "elogind" if s.user_mode => return None,
            "early" | "filesystems" | "root-rw" | "kernel-filesystems" | "kernel-modules" | "device-nodes" | "udevd" | "udev-trigger" | "tmpfiles" | "sysusers" | "sysctl" | "swap" | "random-seed" | "loopback"
            | "hostname" | "hardware-clock" | "syslog" => return None,
            // The one is passed when the network is set up at all, the other waits for a connection.
            "network" => return Some(if wanted { "network-online.target" } else { "network.target" }.into()),
            "dbus" => return Some("dbus.socket".into()),
            "udev-settle" => return Some("systemd-udev-settle.service".into()),
            "elogind" => return Some("systemd-logind.service".into()),
            _ => {}
        }
    }
    Some(format!("{}.service", n.replace("{arg}", "%i")))
}

pub fn make(s: &Service, with: &BTreeSet<String>) -> Vec<Made> {
    let top = top(s.user_mode);
    let name = |end: &str| format!("{top}/{}.{end}", s.name);
    let mut out = s.header(NOTES);
    let once = s.kind == Kind::Oneshot || s.run.is_none();

    out += "\n[Unit]\n";
    let description = if s.description.is_empty() { &s.name } else { &s.description };
    out += &format!("Description={}\n", line(s, description).trim_end_matches('\\'));
    let (mut requires, mut wants, mut after, mut before) = (vec![], vec![], vec![], vec![]);
    let add = |to: &mut Vec<String>, u: String| {
        if !to.contains(&u) {
            to.push(u);
        }
    };
    for n in &s.needs {
        if let Some(u) = unit(s, n, with, true) {
            // Requires= fails on a unit that isn't there.
            add(if with.contains(n) || u == "dbus.socket" { &mut requires } else { &mut wants }, u.clone());
            add(&mut after, u);
        }
    }
    for u in s.wants.iter().filter_map(|n| unit(s, n, with, true)) {
        add(&mut wants, u.clone());
        add(&mut after, u);
    }
    for u in s.after.iter().filter_map(|n| unit(s, n, with, false)) {
        add(&mut after, u);
    }
    if s.name == "network" || s.provides.iter().any(|p| p == "network") {
        add(&mut wants, "network.target".into());
        add(&mut before, "network.target".into());
    }
    if !s.listen.is_empty() {
        add(&mut requires, format!("{}.socket", if s.template() { format!("{}%i", s.name) } else { s.name.clone() }));
    }
    for (key, units) in [("Requires", requires), ("Wants", wants), ("After", after), ("Before", before)] {
        if !units.is_empty() {
            out += &format!("{key}={}\n", units.join(" "));
        }
    }
    if s.restart != Restart::Never {
        // The first start counts too.
        out += &if s.restart_limit > 0 { format!("StartLimitIntervalSec=60\nStartLimitBurst={}\n", s.restart_limit + 1) } else { "StartLimitIntervalSec=0\n".into() };
    }

    out += "\n[Service]\n";
    let kind = match (&s.ready, s.kind) {
        _ if once => "oneshot",
        (_, Kind::Forking) => "forking",
        (Ready::Notify | Ready::Fd(_), _) => "notify",
        (Ready::Bus(_), _) => "dbus",
        _ => "exec",
    };
    out += &format!("Type={kind}\n");
    if once {
        out += "RemainAfterExit=yes\n";
    }
    if let Some(p) = &s.pidfile {
        out += &format!("PIDFile={}\n", line(s, p));
    }
    if let Ready::Bus(n) = &s.ready {
        out += &format!("BusName={}\n", line(s, n));
    }
    let mut argv: Vec<String> = vec![];
    if let Ready::Fd(n) = s.ready {
        // The program takes bash's place, so it stays the main process.
        let script = format!("exec \"$@\" {n}> >(IFS= read -r -N 1 && systemd-notify --ready; exec cat >/dev/null)");
        argv.extend(["/usr/bin/bash".into(), "-c".into(), script, "sh".into()]);
        out += "NotifyAccess=all\n";
    }
    // EnvironmentFile= wins over Environment=; init-sv has it the other way round.
    let env_words = s.env_file.is_some() && !s.env.is_empty();
    if env_words {
        argv.push("/usr/bin/env".into());
        argv.extend(s.env.iter().map(|(k, v)| format!("{k}={v}")));
    }
    argv.extend(s.run.clone().unwrap_or(vec!["/usr/bin/true".into()]));
    out += &format!("ExecStart={}\n", command(s, &argv));
    if let Ready::File(p) = &s.ready {
        // + is as root: the user may not be allowed to look there.
        let plus = if s.user_mode { "" } else { "+" };
        out += &format!("ExecStartPost={plus}{}\n", command(s, &["/bin/sh", "-c", "until [ -e \"$1\" ]; do sleep 0.1; done", "sh", p]));
    }
    if let Some(stop) = &s.stop {
        out += &format!("ExecStop={}\n", command(s, stop));
    }
    if let Some(sig) = &s.reload_signal {
        out += &format!("ExecReload=/bin/kill -{sig} $MAINPID\n");
    }
    for (key, value) in [("User", &s.user), ("Group", &s.group)] {
        if let Some(v) = value {
            out += &format!("{key}={}\n", line(s, v));
        }
    }
    match &s.working_dir {
        Some(d) => out += &format!("WorkingDirectory={}\n", line(s, d)),
        None if s.user.is_some() => out += "WorkingDirectory=~\n",
        None => {}
    }
    if !env_words {
        for (k, v) in &s.env {
            out += &format!("Environment={}\n", word(s, &format!("{k}={v}")));
        }
    }
    if let Some(f) = &s.env_file {
        out += &format!("EnvironmentFile={}\n", line(s, f));
    }
    if s.restart != Restart::Never {
        out += match s.restart {
            Restart::Always if !once => "Restart=always\n",
            _ => "Restart=on-failure\n",
        };
        out += &format!("RestartSec={}\n", number(s.restart_delay));
        // init-sv doubles the delay each time.
        let steps = if s.restart_delay > 0.0 { (s.restart_delay_max / s.restart_delay).log2().ceil() as u64 } else { 0 };
        if steps > 0 {
            out += &format!("RestartSteps={steps}\nRestartMaxDelaySec={}\n", number(s.restart_delay_max));
        }
    }
    if !s.give_up_codes.is_empty() {
        out += &format!("RestartPreventExitStatus={}\n", s.give_up_codes.iter().map(|n| n.to_string()).collect::<Vec<_>>().join(" "));
    }
    out += &format!("TimeoutStartSec={}\nTimeoutStopSec={}\n", if s.start_timeout > 0.0 { number(s.start_timeout) } else { "infinity".into() }, number(s.stop_timeout.max(0.001)));
    if s.watchdog > 0.0 {
        out += &format!("WatchdogSec={}\n", number(s.watchdog));
    }
    if !once {
        if s.stop_signal != "TERM" {
            let sig = &s.stop_signal;
            out += &format!("KillSignal={}{sig}\n", if sig.parse::<i64>().is_ok() { "" } else { "SIG" });
        }
        out += if s.stop_children { "KillMode=mixed\n" } else { "KillMode=process\n" };
    }
    if s.console {
        out += "StandardInput=tty\nStandardOutput=tty\nStandardError=tty\nTTYPath=/dev/console\n";
    } else {
        match s.log {
            Log::Syslog => {}
            Log::File => {
                let to = if s.user_mode { "%h/." } else { "/var/log/" };
                out += &format!("StandardOutput=append:{to}{}{}.log\nStandardError=inherit\n", s.name, if s.template() { "%i" } else { "" });
            }
            Log::Console => out += "StandardOutput=journal+console\nStandardError=inherit\n",
            Log::None => out += "StandardOutput=null\nStandardError=null\n",
        }
    }
    if let Some(l) = &s.login_line {
        out += &format!("UtmpIdentifier={}\nIgnoreSIGPIPE=no\n", line(s, l));
    }
    let limits = [("LimitNOFILE", s.max_open_files.map(|n| n.to_string())), ("TasksMax", s.max_processes.map(|n| n.to_string())), ("Nice", s.nice.map(|n| n.to_string())), ("MemoryMax", s.memory_max.map(|n| n.to_string())), ("CPUWeight", s.cpu_weight.map(|n| n.to_string()))];
    for (key, value) in limits {
        if let Some(v) = value {
            out += &format!("{key}={v}\n");
        }
    }
    if !once {
        out += if s.out_of_memory_continue { "OOMPolicy=continue\n" } else { "OOMPolicy=stop\n" };
    }

    out += "\n[Install]\n";
    if !s.on_demand {
        let target = match (s.user_mode, &s.login_line) {
            (true, _) => "default.target",
            (_, Some(_)) => "getty.target",
            _ => "multi-user.target",
        };
        out += &format!("WantedBy={target}\n");
    }
    if !s.listen.is_empty() {
        out += &format!("Also={}.socket\n", s.name);
    }
    for p in s.provides.iter().filter(|p| *p != "network") {
        out += &format!("Alias={p}.service\n");
    }
    let mut made = vec![file(name("service"), out)];

    if !s.listen.is_empty() {
        let mut out = format!("# Made by package-build from {}\n\n[Unit]\nDescription={}\n\n[Socket]\n", s.from, line(s, description).trim_end_matches('\\'));
        for l in &s.listen {
            out += &match l.strip_prefix("udp:") {
                Some(a) => format!("ListenDatagram={}\n", line(s, a)),
                None => format!("ListenStream={}\n", line(s, l)),
            };
        }
        out += &format!("SocketMode={}\n", s.listen_mode.as_deref().unwrap_or("0666"));
        if let Some(g) = &s.listen_group {
            out += &format!("SocketGroup={}\n", line(s, g));
        }
        made.push(file(name("socket"), out + "\n[Install]\nWantedBy=sockets.target\n"));
    }
    made
}

/// The program a unit's command starts: its file name, past a shell's or
/// env's own words.
fn program(argv: &[String]) -> Option<String> {
    let base = |w: &str| w.rsplit('/').next().unwrap_or(w).to_string();
    let first = base(argv.first()?);
    match first.as_str() {
        "sh" | "bash" => {
            let (_, after) = argv.last()?.rsplit_once("exec ")?;
            Some(base(after.split_whitespace().next()?))
        }
        "env" => argv[1..].iter().find(|w| !w.contains('=') && !w.starts_with('-')).map(|w| base(w)),
        _ => Some(first),
    }
}

/// The package's own unit for `s`: one of that name, or one that starts the
/// same program under a name none of the package's services has (upstream's
/// polkit.service for polkitd). That one gets ours as another name, so that
/// what needs the service finds it.
pub fn own(dir: &Path, s: &Service, with: &BTreeSet<String>) -> Option<(String, Option<Made>)> {
    let file = format!("{}.service", s.name);
    let at = top(s.user_mode);
    let etc = at.replace("usr/lib", "etc");
    if let Some(p) = [at, &etc].iter().map(|d| format!("{d}/{file}")).find(|p| dir.join(p).symlink_metadata().is_ok()) {
        return Some((p, None));
    }
    let run = program(s.run.as_ref()?)?;
    let mut found: Vec<String> = std::fs::read_dir(dir.join(at)).ok()?.flatten().filter(|e| e.path().is_file()).map(|e| e.file_name().to_string_lossy().to_string()).collect();
    found.sort();
    let same = found.into_iter().find(|f| {
        let Some(name) = f.strip_suffix(".service") else { return false };
        if name.ends_with('@') != s.template() || with.contains(name) {
            return false;
        }
        let text = std::fs::read_to_string(dir.join(at).join(f)).unwrap_or_default();
        let starts = |l: &str| l.strip_prefix("ExecStart=").and_then(|c| super::split(c.trim_start_matches(['@', '-', ':', '+', '!'])).ok()).and_then(|a| program(&a));
        text.lines().filter_map(starts).any(|p| p == run)
    })?;
    Some((format!("{at}/{same}"), Some(link(format!("{at}/{file}"), same))))
}
