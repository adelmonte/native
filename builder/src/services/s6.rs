//! s6: s6-rc source definitions in usr/share/s6-rc/sources, the place
//! s6-rc's own manual gives for a package manager's.

use super::{Kind, Log, Made, Ready, Restart, Service, file, number, program, shell};
use std::collections::BTreeSet;

#[cfg(test)]
pub const SAME: &[&str] = &[
    "description", "type", "run", "restart", "restart-delay", "restart-limit", "give-up-codes", "stop-timeout", "stop-signal", "user", "group", "working-dir", "env", "env-file", "max-open-files", "nice",
    "reload-signal",
];

pub const NOTES: &[(&str, &str)] = &[
    ("type=forking", "a shell stays in its place and follows the process in the pidfile"),
    ("pidfile", "the process in it isn't s6's own child"),
    ("stop", "for a daemon, a shell stays in its place and runs it when s6 says TERM; when it fails, the stop signal follows"),
    ("needs", "one outside this package is in wants.d/needs: s6-services makes it a dependency when it's there"),
    ("wants", "s6-rc has no weak dependencies: in wants.d, and s6-services makes one that is enabled a dependency"),
    ("after", "s6-rc has no weak dependencies: in wants.d, and s6-services makes one that is enabled a dependency"),
    ("provides", "in the file provides, which s6-services reads; s6-rc has no other names"),
    ("restart-delay-max", "left out, the delay stays the same"),
    ("ready=fd:", "the message has to end in a newline"),
    ("ready=notify", "only READY=1 is understood"),
    ("start-timeout", "s6-rc then counts it as failed, and doesn't stop it"),
    ("log=file", "in /var/log/<name>.log, or ~/.<name>.log for a user's; it isn't rotated"),
    ("console", "it gets the console, without waiting for another that has it"),
    ("max-processes", "counted per user, not for the service"),
    ("stop-children=true", "reaches the process group only, not a child that left it"),
    ("login-line", "left out, the login record stays until the next login"),
    ("watchdog", "left out"),
    ("memory-max", "left out"),
    ("cpu-weight", "left out"),
    ("out-of-memory", "left out"),
    ("listen", "left out, the program has to open its sockets itself"),
    ("on-demand", "left out, it starts at boot"),
    ("listen-mode", "left out with listen"),
    ("listen-group", "left out with listen"),
];

/// A word for execline: only " and \ mean something inside its quotes.
pub fn quote(w: &str) -> String {
    let plain = !w.is_empty() && w.chars().all(|c| c.is_ascii_alphanumeric() || "/._:+@=-,%".contains(c));
    if plain { w.to_string() } else { format!("\"{}\"", w.replace('\\', "\\\\").replace('"', "\\\"")) }
}

pub fn make(s: &Service, with: &BTreeSet<String>) -> Vec<Made> {
    let top = if s.user_mode { "usr/share/s6-rc/user-sources" } else { "usr/share/s6-rc/sources" };
    let dir = format!("{top}/{}", s.name);
    let milliseconds = |n: f64| format!("{}\n", (n * 1000.0) as u64);
    let oneshot = s.kind == Kind::Oneshot || s.run.is_none();
    let mut made = vec![file(format!("{dir}/type"), if oneshot { "oneshot\n" } else { "longrun\n" })];
    // {arg} stays as it is: s6-services fills it in for an instance.
    let plain = Service { name: s.name.trim_end_matches('@').to_string(), ..s.clone() };
    let setup = shell::setup(&plain);
    let start = |argv: &[String]| format!("{}{}", shell::prefix(&plain), shell::words(&plain, argv));

    for n in s.needs.iter().filter(|n| with.contains(*n)) {
        made.push(file(format!("{dir}/dependencies.d/{n}"), ""));
    }
    // A name s6-rc-compile can't find is an error for the whole database.
    for (sort, names) in [("needs", &s.needs), ("wants", &s.wants), ("after", &s.after)] {
        made.extend(names.iter().filter(|n| sort != "needs" || !with.contains(*n)).map(|n| file(format!("{dir}/wants.d/{sort}/{n}"), "")));
    }
    if !s.provides.is_empty() {
        made.push(file(format!("{dir}/provides"), s.provides.join("\n") + "\n"));
    }

    if oneshot {
        // The words, or a shell for what execline alone can't look up.
        let line = |argv: &[String]| {
            let console = if s.console { "redirfd -r 0 /dev/console redirfd -w 1 /dev/console fdmove -c 2 1 " } else { "" };
            format!("{console}/bin/sh -c {}\n", quote(&format!("{setup}exec {}", start(argv))))
        };
        let head = s.header(NOTES);
        made.push(file(format!("{dir}/up"), head + &s.run.as_ref().map_or("true\n".into(), |r| line(r))));
        if let Some(stop) = &s.stop {
            made.push(file(format!("{dir}/down"), line(stop)));
            made.push(file(format!("{dir}/timeout-down"), milliseconds(s.stop_timeout)));
        }
        if s.start_timeout > 0.0 {
            made.push(file(format!("{dir}/timeout-up"), milliseconds(s.start_timeout)));
        }
        return made;
    }

    let run = s.run.as_ref().unwrap();
    let mut out = format!("#!/bin/sh\n{}", s.header(NOTES));
    out += match (s.console || s.log == Log::Console, s.log) {
        (true, _) => "exec </dev/console >/dev/console 2>&1\n",
        (_, Log::None) => "exec </dev/null >/dev/null 2>&1\n",
        _ => "exec </dev/null 2>&1\n",
    };
    if s.log == Log::File && !s.console {
        let to = if s.user_mode { "$HOME/." } else { "/var/log/" };
        out += &format!("exec >>\"{to}{}{}.log\" 2>&1\n", s.name, if s.template() { "{arg}" } else { "" });
    }
    let timeout = |flag: &str| if s.start_timeout > 0.0 { format!("{flag} {} ", (s.start_timeout * 1000.0) as u64) } else { String::new() };
    let (fd, tell) = match &s.ready {
        Ready::Started => (None, String::new()),
        Ready::Fd(n) => (Some(*n), String::new()),
        Ready::Notify => (Some(3), format!("s6-notify-fd-from-socket {}", timeout("-t"))),
        Ready::File(_) | Ready::Bus(_) => {
            made.push(program(format!("{dir}/data/check"), format!("#!/bin/sh\n{}\n", shell::check(&plain).unwrap())));
            (Some(3), format!("s6-notifyoncheck -d -n 0 -w 100 {}", timeout("-T")))
        }
    };
    if let Some(n) = fd {
        made.push(file(format!("{dir}/notification-fd"), format!("{n}\n")));
        if s.start_timeout > 0.0 {
            made.push(file(format!("{dir}/timeout-up"), milliseconds(s.start_timeout)));
        }
    }
    out += &setup;
    let stop = s.stop.as_ref().map(|c| start(c));
    let pidfile = s.pidfile.as_ref().map(|p| shell::word(&plain, p));
    out += &match (&pidfile, &stop) {
        (Some(p), _) if s.kind == Kind::Forking => shell::follow(&plain, &start(run), p, stop.as_deref()),
        (_, Some(stop)) => shell::attend(&plain, &format!("{tell}{}", start(run)), stop),
        _ => format!("exec {tell}{}\n", start(run)),
    };
    made.push(program(format!("{dir}/run"), out));

    let mut finish = "#!/bin/sh\n# Run when it has ended, with its exit code, signal, name and process group.\n".to_string();
    // Only a kill ends the shell in the program's place before the program.
    if s.kind == Kind::Forking || s.stop.is_some() {
        let file = if s.kind == Kind::Forking { pidfile.as_deref().unwrap() } else { "main.pid" };
        finish += &format!("[ \"$1\" -lt 256 ] || kill -KILL $(cat {file}) 2>/dev/null\n");
    }
    if s.stop_children {
        finish += "kill -TERM -- \"-$4\" 2>/dev/null\n";
    }
    finish += "[ \"$(s6-svstat -o wantedup .)\" = true ] || exit 0\n";
    // 125 tells s6 not to start it again.
    if !s.give_up_codes.is_empty() {
        let codes: Vec<String> = s.give_up_codes.iter().map(|n| n.to_string()).collect();
        finish += &format!("case $1 in {}) exit 125 ;; esac\n", codes.join("|"));
    }
    match s.restart {
        Restart::Never => finish += "exit 125\n",
        Restart::OnFailure => finish += "[ \"$1\" = 0 ] && exit 125\n",
        Restart::Always => {}
    }
    if s.restart != Restart::Never {
        finish += &format!("sleep {}\n", number(s.restart_delay));
        if s.restart_limit > 0 {
            finish += &format!("exec s6-permafailon 60 {} 0-255,SIGHUP,SIGINT,SIGQUIT,SIGILL,SIGTRAP,SIGABRT,SIGBUS,SIGFPE,SIGKILL,SIGSEGV,SIGPIPE,SIGALRM,SIGTERM,SIGSYS true\n", s.restart_limit + 1);
        }
    }
    made.push(program(format!("{dir}/finish"), finish));
    made.push(file(format!("{dir}/timeout-finish"), milliseconds(s.restart_delay + 5.0)));
    if s.stop_timeout > 0.0 {
        made.push(file(format!("{dir}/timeout-kill"), milliseconds(s.stop_timeout)));
    }
    if s.stop_children {
        made.push(file(format!("{dir}/flag-timeout-killpg"), ""));
    }
    // The shell in its place takes TERM, and sends the right one.
    if s.stop_signal != "TERM" && s.stop.is_none() && s.kind != Kind::Forking {
        made.push(file(format!("{dir}/down-signal"), format!("SIG{}\n", s.stop_signal)));
    }
    if let Some(sig) = s.reload_signal.as_ref().filter(|r| *r != "HUP") {
        made.push(file(format!("{dir}/reload-signal"), format!("SIG{sig}\n")));
    }
    // Its output, piped to a service of its own. Without one it goes to s6's
    // catch-all log.
    if s.log == Log::Syslog && !s.console && !s.is_syslog() && !s.template() {
        let log = format!("{}-log", s.name);
        made.push(file(format!("{dir}/producer-for"), format!("{log}\n")));
        made.push(file(format!("{top}/{log}/type"), "longrun\n"));
        made.push(file(format!("{top}/{log}/consumer-for"), format!("{}\n", s.name)));
        made.push(program(format!("{top}/{log}/run"), format!("#!/bin/sh\n# {}'s output, to the system log.\nexec logger -t {} -p daemon.info\n", s.name, s.name)));
    }
    made
}
