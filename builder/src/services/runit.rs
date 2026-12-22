//! runit: a service directory in etc/sv, where Void and Debian
//! runit systems and their manuals have them.

use super::{Body, Kind, Log, Made, Ready, Restart, Service, number, program, shell};

#[cfg(test)]
pub const SAME: &[&str] = &["description", "run", "restart-delay", "give-up-codes", "stop-signal", "user", "group", "working-dir", "env", "env-file", "max-open-files", "nice", "reload-signal", "login-line"];

pub const NOTES: &[(&str, &str)] = &[
    ("type=oneshot", "runit only has daemons: after its command it sleeps, so that it counts as up"),
    ("type=forking", "a shell stays in its place and follows the process in the pidfile"),
    ("pidfile", "the process in it isn't runit's own child"),
    ("stop", "for a daemon, runit doesn't take note that the program has ended before the command has"),
    ("needs", "waited for when it's enabled; it isn't started otherwise, and stopping it doesn't stop this one"),
    ("wants", "waited for when it's enabled; it isn't started otherwise"),
    ("after", "waited for when it's enabled"),
    ("provides", "runit has no other names: link the service directory under that name"),
    ("restart=never", "taken down when it ends, sv up starts it again"),
    ("restart=on-failure", "taken down after a clean exit"),
    ("restart-limit", "left out, runit tries for ever"),
    ("restart-delay-max", "left out, the delay stays the same"),
    ("ready=notify", "runit doesn't know sd_notify, so it counts as ready once started"),
    ("ready=fd:", "sv start and the services that need it look for the message in a file"),
    ("ready=file:", "sv start and the services that need it look for the file"),
    ("start-timeout", "left out, sv has its own (sv -w)"),
    ("stop-timeout", "left out, sv has its own: sv -w <seconds> force-stop kills it"),
    ("log=file", "in /var/log/<name>.log, or ~/.<name>.log for a user's; it isn't rotated"),
    ("console", "it gets the console, without waiting for another that has it"),
    ("max-processes", "counted per user, not for the service"),
    ("stop-children=true", "reaches the process group only, not a child that left it"),
    ("watchdog", "left out"),
    ("memory-max", "left out"),
    ("cpu-weight", "left out"),
    ("out-of-memory", "left out"),
    ("listen", "left out, the program has to open its sockets itself"),
    ("on-demand", "left out, it starts at boot"),
    ("listen-mode", "left out with listen"),
    ("listen-group", "left out with listen"),
];

pub fn make(s: &Service) -> Vec<Made> {
    let top = if s.user_mode { "etc/user/sv" } else { "etc/sv" };
    let dir = format!("{top}/{}", s.name);
    let mark = "# Changes made here are kept when the package is updated.\n";
    let mut out = format!("#!/bin/sh\n{}{mark}", s.header(NOTES));
    // An instance's directory has its name: getty@tty1.
    let arg = if s.template() { "arg=${PWD##*@}\n" } else { "" };
    out += arg;
    out += match (s.console || s.log == Log::Console, s.log) {
        (true, _) => "exec </dev/console >/dev/console 2>&1\n",
        (_, Log::None) => "exec </dev/null >/dev/null 2>&1\n",
        _ => "exec </dev/null 2>&1\n",
    };
    if s.log == Log::File && !s.console {
        let to = if s.user_mode { "\"$HOME/.${PWD##*/}.log\"" } else { "\"/var/log/${PWD##*/}.log\"" };
        out += &format!("exec >>{to} 2>&1\n");
    }
    out += "rm -f supervise/started supervise/ready\n";
    // Only a service with a runsv answers: one that isn't enabled is passed over.
    for (names, act, end) in [(&s.needs, "start", " || exit 1"), (&s.wants, "start", ""), (&s.after, "check", "")] {
        if !names.is_empty() {
            let list = names.iter().map(|n| n.replace("{arg}", "$arg")).collect::<Vec<_>>().join(" ");
            out += &format!("for s in {list}; do\n\tsv status \"../$s\" >/dev/null 2>&1 || continue\n\tsv {act} \"../$s\" >/dev/null{end}\ndone\n");
        }
    }
    let setup = shell::setup(s);
    let start = |argv: &[String]| format!("{}{}", shell::prefix(s), shell::words(s, argv));
    let mut check = shell::check(s).map(|c| format!("exec 2>/dev/null\n{c}\n"));
    let mut finish = String::new();
    let mut commands = vec![];
    // Without its mark the program never ran: a service it needs isn't up.
    finish += "[ -e supervise/started ] || exit 0\nrm -f supervise/started\n";
    match (&s.run, s.kind) {
        (None, _) => out += ": >supervise/started\nexec sleep infinity\n",
        (Some(run), Kind::Oneshot) => {
            // up and down on their own, so that a boot script can run them too.
            commands.push(("up", start(run)));
            out += ": >supervise/started\n./up || exit\n: >supervise/ready\nexec sleep infinity\n";
            check = Some("[ -e supervise/ready ]\n".into());
            if let Some(stop) = &s.stop {
                commands.push(("down", start(stop)));
                finish += "[ -e supervise/ready ] && ./down\n";
            }
            finish += "[ -e supervise/ready ] && { rm -f supervise/ready; exit 0; }\n";
        }
        (Some(run), Kind::Forking) => {
            let pidfile = shell::word(s, s.pidfile.as_ref().unwrap());
            out += &format!(": >supervise/started\n{setup}{}", shell::follow(s, &start(run), &pidfile, None));
        }
        (Some(run), Kind::Daemon) => {
            let mut ready = String::new();
            if let Ready::Fd(n) = s.ready {
                ready = format!(" {n}>\"$ready\"");
                out += "ready=$PWD/supervise/ready\n: >\"$ready\"\n";
                check = Some("[ -s supervise/ready ]\n".into());
            }
            // A process group of its own, so that stopping reaches its children.
            let own = if s.stop_children { "setsid " } else { "" };
            out += &format!("{setup}: >supervise/started\nexec {own}{}{ready}\n", start(run));
        }
    }
    // What runsv does next: it starts it again unless it's taken down here.
    let down = "sv down .\nexit 0\n";
    if s.run.is_some() {
        if let Some(l) = &s.login_line {
            finish += &format!("utmpset -w {}\n", shell::word(s, l));
        }
        if !s.give_up_codes.is_empty() {
            let codes: Vec<String> = s.give_up_codes.iter().map(|n| n.to_string()).collect();
            finish += &format!("case $1 in {}) sv down .; exit 0 ;; esac\n", codes.join("|"));
        }
        match s.restart {
            Restart::Never => finish += down,
            Restart::OnFailure => finish += "[ \"$1\" = 0 ] && { sv down .; exit 0; }\n",
            Restart::Always => {}
        }
        if s.restart != Restart::Never {
            // Not when it was told to stop. runsv itself waits a second.
            finish += &format!("case $(cat supervise/stat) in *'want down'*) ;; *) sleep {} ;; esac\n", number(s.restart_delay));
        }
    }
    let head = |what: &str| format!("#!/bin/sh\n# {what}\n# Made by package-build from {}\n{mark}{arg}", s.from);
    let mut made = vec![program(format!("{dir}/run"), out)];
    if s.run.is_some() {
        made.push(program(format!("{dir}/finish"), format!("{}{finish}", head("Run when it has ended."))));
    }
    for (name, line) in commands {
        made.push(program(format!("{dir}/{name}"), format!("{}{setup}exec {line}\n", head(if name == "up" { "Starts it." } else { "Stops it." }))));
    }
    if let Some(c) = check {
        made.push(program(format!("{dir}/check"), format!("{}{c}", head("Whether it's ready, for sv start and sv check."))));
    }
    // control/t runs in place of the TERM signal; when it fails, TERM is sent.
    // runit gives it the program's pid only since 2.3.0.
    let pid = "pid=${1:-$(cat supervise/pid)}\n";
    if let (Some(stop), Kind::Forking) = (&s.stop, s.kind) {
        let pidfile = shell::word(s, s.pidfile.as_ref().unwrap());
        made.push(program(format!("{dir}/control/t"), format!("{}read -r MAINPID _ <{pidfile}\nexport MAINPID\n{setup}exec {}\n", head("Stops it."), start(stop))));
    }
    if s.kind == Kind::Daemon && s.run.is_some() {
        let group = if s.stop_children { "-" } else { "" };
        if let Some(stop) = &s.stop {
            made.push(program(format!("{dir}/control/t"), format!("{}{pid}export MAINPID=\"$pid\"\n{setup}exec {}\n", head("Stops it."), start(stop))));
        } else if s.stop_children || s.stop_signal != "TERM" {
            made.push(program(format!("{dir}/control/t"), format!("{}{pid}kill -{} -- \"{group}$pid\"\n", head("Stops it."), s.stop_signal)));
        }
        if let Some(sig) = s.reload_signal.as_ref().filter(|r| *r != "HUP") {
            made.push(program(format!("{dir}/control/h"), format!("{}{pid}kill -{sig} \"$pid\"\n", head("sv reload."))));
        }
    }
    let logged = s.log == Log::Syslog && !s.console && !s.is_syslog() && s.run.is_some();
    if logged {
        made.push(program(format!("{dir}/log/run"), format!("#!/bin/sh\n# Its output, to the system log.\nname=${{PWD%/log}}\nexec logger -t \"${{name##*/}}\" -p daemon.info\n")));
    }
    // runsv keeps its state here: a link, so that nothing is written to /etc.
    // A user's and an instance's directory is a copy, and has its own.
    if !s.user_mode && !s.template() {
        made.push(Made { path: format!("{dir}/supervise"), body: Body::Link(format!("/run/runit/supervise.{}", s.name)) });
        if logged {
            made.push(Made { path: format!("{dir}/log/supervise"), body: Body::Link(format!("/run/runit/supervise.{}.log", s.name)) });
        }
    }
    made
}
