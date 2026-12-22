//! OpenRC: a script in etc/init.d, run under supervise-daemon when the
//! service is a daemon. OpenRC reads no other directory a package may use.

use super::{Kind, Log, Made, Ready, Restart, Service, program, shell};

#[cfg(test)]
pub const SAME: &[&str] = &[
    "description", "type", "run", "pidfile", "wants", "after", "provides", "restart-delay", "restart-limit", "stop-timeout", "stop-signal", "user", "group", "working-dir", "env", "env-file",
    "max-open-files", "nice", "reload-signal", "memory-max", "cpu-weight", "max-processes",
];

pub const NOTES: &[(&str, &str)] = &[
    ("needs", "one that isn't installed doesn't keep this one from starting"),
    ("stop", "for a daemon, supervise-daemon starts the program again when the command goes on for longer than restart-delay after it has ended; that one gets the signal"),
    ("restart=on-failure", "supervise-daemon also restarts it after a clean exit"),
    ("restart=never", "started without a supervisor"),
    ("ready=fd:", "the message has to end in a newline"),
    ("ready=notify", "only READY=1 is understood"),
    ("start-timeout", "OpenRC waits without a limit for a program that says when it's ready"),
    ("restart-delay-max", "the delay grows by a step each time, it doesn't double"),
    ("log=file", "in /var/log/<name>.log, or ~/.<name>.log for a user's; it isn't rotated"),
    ("console", "for a daemon left out, there is no console to hold"),
    ("stop-children=true", "reaches the process group only, not a child that left it"),
    ("give-up-codes", "left out, it is restarted up to the limit"),
    ("watchdog", "left out"),
    ("out-of-memory", "left out"),
    ("login-line", "left out, the login record stays until the next login"),
    ("listen", "left out, the program has to open its sockets itself"),
    ("on-demand", "left out, it starts at boot"),
    ("listen-mode", "left out with listen"),
    ("listen-group", "left out with listen"),
];

/// OpenRC's own names for what init-sv's services call differently. early
/// is its boot runlevel, which ends before any other starts.
fn renamed(n: &str) -> Option<&str> {
    match n {
        "early" => None,
        "network" => Some("net"),
        "syslog" => Some("logger"),
        "filesystems" => Some("localmount"),
        "root-rw" => Some("root"),
        "kernel-modules" => Some("modules"),
        "hardware-clock" => Some("hwclock"),
        n => Some(n),
    }
}

/// Words for a value OpenRC splits at white space, joins with single spaces
/// and evaluates. One that wouldn't come through that is put in a variable
/// of its own (in `vars`), and the value has the variable's name.
fn evaluated(s: &Service, words: &[String], name: &str, vars: &mut String) -> String {
    let mut out = vec![];
    for (i, w) in words.iter().enumerate() {
        let quoted = shell::word(s, w);
        if quoted.starts_with(|c: char| c.is_ascii_alphanumeric() || "/._:+@=-,%".contains(c)) && !quoted.contains(['\'', '"']) {
            out.push(quoted);
        } else {
            *vars += &format!("{name}_{i}={quoted}\n");
            out.push(format!("\\\"\\${name}_{i}\\\""));
        }
    }
    format!("\"{}\"", out.join(" "))
}

pub fn make(s: &Service) -> Vec<Made> {
    let mut out = format!("#!/sbin/openrc-run\n{}# Changes made here are kept when the package is updated.\n\n", s.header(NOTES));
    if !s.description.is_empty() {
        out += &format!("description={}\n", shell::quote(&s.description));
    }
    // getty@tty1 is a link to getty@.
    if s.template() {
        out += "arg=${RC_SVCNAME#*@}\n";
    }
    let supervised = s.kind == Kind::Daemon && s.run.is_some() && s.restart != Restart::Never;
    let seconds = |n: f64| (n.ceil() as u64).max(1);
    let delay = |n: f64| if n.fract() == 0.0 { n.to_string() } else { format!("{}ms", (n * 1000.0).round()) };
    let retry = format!("SIG{}/{}/SIGKILL/5", s.stop_signal, seconds(s.stop_timeout));
    let mut before = String::new();

    match (&s.run, s.kind) {
        (Some(run), Kind::Daemon | Kind::Forking) => {
            let one = |w: &str| vec![w.to_string()];
            let mut set = |key: &str, words: &[String]| {
                let value = evaluated(s, words, key, &mut out);
                out += &format!("{key}={value}\n");
            };
            set("command", &run[..1]);
            if run.len() > 1 {
                set("command_args", &run[1..]);
            }
            match (&s.user, &s.group) {
                (Some(u), Some(g)) => set("command_user", &one(&format!("{u}:{g}"))),
                (Some(u), None) => set("command_user", &one(u)),
                _ => {}
            }
            match &s.working_dir {
                Some(d) => set("directory", &one(d)),
                // supervise-daemon takes ~ for the user's home, quoted so that the shell doesn't.
                None if s.user.is_some() => out += "directory=\"'~'\"\n",
                None if s.user_mode => set("directory", &one("~")),
                None => out += "directory=/\n",
            }
            let mut args = vec![];
            if let (None, Some(g)) = (&s.user, &s.group) {
                args.push(format!("--group {}", shell::word(s, g)));
            }
            if let Some(n) = s.nice {
                args.push(format!("--nicelevel {n}"));
            }
            if s.kind == Kind::Forking {
                out += &format!("pidfile={}\nretry={retry}\n", shell::word(s, s.pidfile.as_ref().unwrap()));
            } else if supervised {
                out += &format!("supervisor=supervise-daemon\nretry={retry}\nrespawn_delay={}\nrespawn_max={}\nrespawn_period=60\n", delay(s.restart_delay), s.restart_limit);
                args.push(format!("--respawn-delay-step {0} --respawn-delay-cap {1}", seconds(s.restart_delay), seconds(s.restart_delay_max)));
            } else {
                out += &format!("command_background=yes\npidfile=\"/run/$RC_SVCNAME.pid\"\nretry={retry}\n");
            }
            if !args.is_empty() {
                let var = if supervised { "supervise_daemon_args" } else { "start_stop_daemon_args" };
                out += &format!("{var}=\"{}\"\n", args.join(" "));
            }
            if s.stop_children && supervised {
                out += "stopgroup=yes\n";
            }
            match &s.ready {
                Ready::Notify if s.kind == Kind::Daemon => out += "notify=socket:ready\n",
                Ready::Fd(n) => out += &format!("notify=fd:{n}\n"),
                _ => {}
            }
            let log = |to: &str| format!("output_log={to}\nerror_log={to}\n");
            if s.kind == Kind::Daemon {
                match s.log {
                    Log::Syslog if s.is_syslog() => out += &log("/dev/console"),
                    Log::Syslog => out += "output_logger=\"logger -t $RC_SVCNAME -p daemon.info\"\nerror_logger=$output_logger\n",
                    Log::File => out += &log(if s.user_mode { "\"$HOME/.$RC_SVCNAME.log\"" } else { "\"/var/log/$RC_SVCNAME.log\"" }),
                    Log::Console => out += &log("/dev/console"),
                    Log::None => out += &log("/dev/null"),
                }
            }
            // The rest a program gets from the shell that starts it.
            if let Some(u) = &s.user {
                before += &format!("export LOGNAME={0}\nSHELL=$(getent passwd {0} | cut -d: -f7)\nexport SHELL\n", shell::word(s, u));
            }
            if s.env_file.is_some() {
                before += &shell::setup(&Service { user: None, ..s.clone() }).replace("|| exit 111", "|| return 1");
            }
            for (k, v) in &s.env {
                before += &format!("export {}\n", shell::word(s, &format!("{k}={v}")));
            }
        }
        _ => {}
    }
    if let (Some(n), true) = (s.max_open_files, s.kind != Kind::Oneshot) {
        out += &format!("rc_ulimit=\"-n {n}\"\n");
    }
    let mut group = vec![];
    if s.kind != Kind::Oneshot {
        group.extend(s.memory_max.map(|n| format!("memory.max {n}")));
        group.extend(s.cpu_weight.map(|n| format!("cpu.weight {n}")));
        group.extend(s.max_processes.map(|n| format!("pids.max {n}")));
    }
    if !group.is_empty() {
        out += &format!("rc_cgroup_settings=\"\n{}\n\"\n", group.join("\n"));
    }
    if supervised && s.reload_signal.is_some() {
        out += "extra_started_commands=reload\n";
    }

    out += "\ndepend() {\n";
    let names = |l: &[String]| l.iter().filter_map(|n| renamed(n)).map(|n| n.replace("{arg}", "$arg")).collect::<Vec<_>>();
    if s.name == "early" {
        out += "\tkeyword -shutdown\n";
    }
    for n in names(&s.needs) {
        // need fails on a name nothing has; want takes it when it's there.
        out += &format!("\tif [ -e \"${{RC_SERVICE%/*}}/{n}\" ]; then need {n}; else want {n}; fi\n");
    }
    for (key, list) in [("want", names(&s.wants)), ("after", names(&s.wants)), ("after", names(&s.after)), ("provide", names(&s.provides))] {
        if !list.is_empty() {
            out += &format!("\t{key} {}\n", list.join(" "));
        }
    }
    out += "\t:\n}\n";

    if !before.is_empty() || s.kind == Kind::Forking {
        let clean = s.pidfile.as_ref().map_or(String::new(), |p| format!("rm -f {}\n", shell::word(s, p)));
        out += &format!("\nstart_pre() {{\n{clean}{before}}}\n");
    }
    if let Some(check) = shell::check(s) {
        let tries = if s.start_timeout > 0.0 { format!("[ $i -lt {} ]", (s.start_timeout * 10.0) as u64) } else { "true".into() };
        out += &format!("\n# Started once it's ready.\nstart_post() {{\n\tlocal i=0\n\twhile {tries}; do\n\t\t{check} && return 0\n\t\tsleep 0.1\n\t\ti=$((i + 1))\n\tdone\n\teerror \"$RC_SVCNAME isn't ready\"\n\treturn 1\n}}\n");
    }
    // Run in a shell of its own, so nothing it sets stays.
    let body = |argv: &[String]| format!("(\n{}exec {}{}\n)", shell::setup(s), shell::prefix(s), shell::words(s, argv));
    let short = if s.description.is_empty() { "$RC_SVCNAME".into() } else { s.description.replace(['"', '\\', '$', '`'], "") };
    match (&s.run, s.kind) {
        (None, _) => out += "\nstart() {\n\t:\n}\n",
        (Some(run), Kind::Oneshot) => {
            out += &format!("\nstart() {{\nebegin \"{short}\"\n{}\neend $?\n}}\n", body(run));
            if let Some(stop) = &s.stop {
                out += &format!("\nstop() {{\nebegin \"Stopping $RC_SVCNAME\"\n{}\neend $?\n}}\n", body(stop));
            }
        }
        (_, _) => {
            if let Some(stop) = &s.stop {
                let pid = if supervised { "MAINPID=$(service_get_value child_pid)" } else { "read -r MAINPID _ <\"$pidfile\"" };
                out += &format!("\n# Its own stop command first; the signal is for what is left.\nstop_pre() {{\n{pid}\nexport MAINPID\n{}\nreturn 0\n}}\n", body(stop));
            }
            if let (true, Some(sig)) = (supervised, &s.reload_signal) {
                out += &format!("\nreload() {{\n\tebegin \"Reloading $RC_SVCNAME\"\n\tsupervise-daemon \"$RC_SVCNAME\" --signal {sig}\n\teend $?\n}}\n");
            }
        }
    }
    let top = if s.user_mode { "etc/user/init.d" } else { "etc/init.d" };
    vec![program(format!("{top}/{}", s.name), out)]
}
