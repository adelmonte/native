//! dinit: a service description in usr/lib/dinit.d, and a script beside it
//! where a description can't say it.

use super::{Kind, Log, Made, Ready, Restart, Service, file, number, program, shell};
use std::collections::BTreeSet;

#[cfg(test)]
pub const SAME: &[&str] = &[
    "description", "type", "run", "stop", "pidfile", "wants", "after", "restart-delay", "restart-limit", "start-timeout", "stop-timeout", "stop-signal", "user", "group", "working-dir", "env",
    "env-file", "max-open-files", "nice", "login-line", "console",
];

pub const NOTES: &[(&str, &str)] = &[
    ("needs", "one that isn't installed doesn't keep this one from starting"),
    ("restart=on-failure", "after a crash dinit also restarts the services that need this one"),
    ("ready=notify", "dinit doesn't know sd_notify, so it counts as ready once started"),
    ("ready=fd:", "the message has to end in a newline"),
    ("log=syslog", "kept in memory instead (dinitctl catlog)"),
    ("log=file", "in /var/log/dinit-<name>.log, or ~/.dinit-<name>.log for a user's; it isn't rotated"),
    ("max-processes", "counted per user, not for the service"),
    ("stop-children=true", "reaches the process group only, not a child that left it"),
    ("provides", "dinit has no other names: put a service of that name in /etc/dinit.d, with type = internal and depends-on: this one"),
    ("give-up-codes", "left out, it is restarted up to the limit"),
    ("restart-delay-max", "left out, the delay stays the same"),
    ("watchdog", "left out"),
    ("reload-signal", "dinit has no reload: dinitctl signal <signal> <name>"),
    ("memory-max", "left out"),
    ("cpu-weight", "left out"),
    ("out-of-memory", "left out"),
    ("listen", "only a single socket file is opened by dinit; others are left to the program"),
    ("on-demand", "left out, it starts at boot"),
    ("listen-mode", "for the socket file dinit opens"),
    ("listen-group", "for the socket file dinit opens"),
];

/// A word of a command. dinit takes quotes away, then fills in $names.
fn word(s: &Service, w: &str) -> String {
    let quoted = |t: &str| {
        let plain = !t.is_empty() && t.chars().all(|c| c.is_ascii_alphanumeric() || "/._:+@=-,%".contains(c));
        if plain { t.to_string() } else { format!("\"{}\"", t.replace('\\', "\\\\").replace('"', "\\\"").replace('$', "$$")) }
    };
    let (home, rest) = shell::home(w);
    let start = match home {
        true if s.user_mode => "${HOME}",
        true => "/root",
        false => "",
    };
    let parts: Vec<String> = if s.template() { rest.split("{arg}").map(String::from).collect() } else { vec![rest.to_string()] };
    let alone = parts.len() == 1 && !home;
    let rest: Vec<String> = parts.iter().map(|p| if p.is_empty() && !alone { String::new() } else { quoted(p) }).collect();
    format!("{start}{}", rest.join("${1}"))
}

pub fn make(s: &Service, with: &BTreeSet<String>) -> Vec<Made> {
    let base = s.name.trim_end_matches('@');
    let top = if s.user_mode { "usr/lib/dinit.d/user" } else { "usr/lib/dinit.d" };
    let mut out = s.header(NOTES);
    let mut more = vec![];
    let polled = shell::check(s).is_some();
    // A description is lines: a word with a newline needs a script, and so
    // does what only a shell can do.
    let lines = s.run.iter().chain(&s.stop).flatten().chain(s.env.iter().map(|(_, v)| v)).any(|w| w.contains(['\n', '\r']));
    // dinit doesn't tell a stop command which process it is: the script that
    // starts the program writes it down.
    let main = match (&s.stop, s.kind) {
        (Some(_), Kind::Daemon) => {
            let at = if s.user_mode { "\"${XDG_RUNTIME_DIR:-$HOME}\"" } else { "/run" };
            Some(format!("{at}/dinit-{base}{}.pid", if s.template() { "@\"$arg\"" } else { "" }))
        }
        (Some(_), Kind::Forking) => s.pidfile.as_ref().map(|p| shell::word(s, p)),
        _ => None,
    };
    let script = main.is_some() || lines || polled || s.group.is_some() || s.env_file.is_some();
    let kind = match (&s.run, s.kind) {
        (None, _) => "internal",
        (_, Kind::Daemon) => "process",
        (_, Kind::Oneshot) => "scripted",
        (_, Kind::Forking) => "bgprocess",
    };
    out += &format!("type = {kind}\n");
    let mut command = |key: &str, argv: &[String], poll: &str| {
        let line = if script {
            let end = if key == "command" { "start" } else { "stop" };
            let path = format!("{top}/scripts/{base}.{end}");
            let arg = if s.template() { "arg=$1\n" } else { "" };
            let pid = match &main {
                Some(p) if key == "stop-command" => format!("read -r MAINPID _ <{p}\nexport MAINPID\n"),
                Some(p) if s.kind == Kind::Daemon => format!("echo $$ >{p}\n"),
                _ => String::new(),
            };
            more.push(program(&path, format!("#!/bin/sh\n# Made by package-build from {}\n{arg}{pid}{}{poll}exec {}{}\n", s.from, shell::setup(s), shell::prefix(s), shell::words(s, argv))));
            format!("/{path}{}", if s.template() { " ${1}" } else { "" })
        } else {
            let mut words: Vec<String> = vec![];
            if let Some(n) = s.max_processes {
                words.push(format!("/usr/bin/prlimit --nproc={n}"));
            }
            if !s.env.is_empty() {
                words.push("/usr/bin/env".into());
                words.extend(s.env.iter().map(|(k, v)| word(s, &format!("{k}={v}"))));
            }
            words.extend(argv.iter().map(|w| word(s, w)));
            words.join(" ")
        };
        out += &format!("{key} = {line}\n");
    };
    if let Some(run) = &s.run {
        command("command", run, &shell::poll(s));
    }
    if let Some(stop) = &s.stop {
        command("stop-command", stop, "");
    }
    if s.run.is_some() {
        if script {
            out += "working-dir = /\n";
        } else {
            if let Some(u) = &s.user {
                out += &format!("run-as = {}\nload-options: export-passwd-vars\n", word(s, u));
            }
            let dir = match &s.working_dir {
                Some(d) => word(s, d),
                None if s.user.is_some() || s.user_mode => "${HOME}".into(),
                None => "/".into(),
            };
            out += &format!("working-dir = {dir}\n");
            if let Some(n) = s.max_open_files {
                out += &format!("rlimit-nofile = {n}\n");
            }
            if let Some(n) = s.nice {
                out += &format!("nice = {n}\n");
            }
        }
    }
    if let Some(p) = &s.pidfile {
        out += &format!("pid-file = {}\n", word(s, p));
    }
    if let Ready::Fd(n) = s.ready {
        out += &format!("ready-notification = pipefd:{n}\n");
    } else if polled {
        out += "ready-notification = pipefd:4\n";
    }

    // depends-on fails on a service that isn't there; the names in a .d
    // directory are taken when they are.
    let mut dir = |key: &str, short: &str, names: Vec<&String>| {
        if !names.is_empty() {
            out += &format!("{key}.d = /{top}/{base}.d/{short}\n");
            more.extend(names.iter().map(|n| file(format!("{top}/{base}.d/{short}/{n}"), "")));
        }
    };
    let known = |n: &&String| with.contains(*n) || n.contains("{arg}");
    dir("depends-on", "needs", s.needs.iter().filter(|n| !known(n)).collect());
    dir("waits-for", "wants", s.wants.iter().filter(|n| !known(n)).collect());
    for (key, names) in [("depends-on", &s.needs), ("waits-for", &s.wants)] {
        for n in names.iter().filter(known) {
            out += &format!("{key}: {}\n", n.replace("{arg}", "${1}"));
        }
    }
    for n in &s.after {
        out += &format!("after: {}\n", n.replace("{arg}", "${1}"));
    }

    if s.run.is_some() {
        out += match s.restart {
            Restart::Always if s.kind != Kind::Oneshot => "restart = yes\nsmooth-recovery = yes\n",
            Restart::Always => "restart = yes\n",
            Restart::OnFailure => "restart = on-failure\n",
            Restart::Never => "restart = no\n",
        };
        if s.restart != Restart::Never {
            out += &format!("restart-delay = {}\nrestart-limit-interval = 60\nrestart-limit-count = {}\n", number(s.restart_delay), s.restart_limit);
        }
        out += &format!("start-timeout = {}\nstop-timeout = {}\n", number(s.start_timeout), number(s.stop_timeout));
        if s.kind != Kind::Oneshot && s.stop_signal != "TERM" {
            out += &format!("term-signal = {}\n", s.stop_signal);
        }
        if !s.stop_children {
            out += "options: signal-process-only\n";
        }
        if s.console {
            out += if s.kind == Kind::Daemon { "options: runs-on-console\n" } else { "options: starts-on-console\n" };
        } else {
            match s.log {
                Log::Syslog => out += "log-type = buffer\n",
                Log::File => {
                    let at = if s.user_mode { "${HOME}/.dinit-" } else { "/var/log/dinit-" };
                    out += &format!("logfile = {at}{base}{}.log\n", if s.template() { "@${1}" } else { "" });
                }
                Log::Console => out += "options: shares-console\n",
                Log::None => out += "log-type = none\n",
            }
        }
        if s.is_syslog() {
            out += "options: starts-log\n";
        }
        if let (Some(l), Kind::Daemon) = (&s.login_line, s.kind) {
            out += &format!("inittab-line = {}\n", word(s, l));
        }
        if let [l] = &s.listen[..]
            && (l.starts_with('/') || l.starts_with("~/"))
        {
            out += &format!("socket-listen = {}\nsocket-permissions = {}\n", word(s, l), s.listen_mode.as_deref().unwrap_or("666"));
            if let Some(g) = &s.listen_group {
                out += &format!("socket-gid = {}\n", word(s, g));
            }
        }
    }
    let mut made = vec![file(format!("{top}/{base}"), out)];
    made.extend(more);
    made
}
