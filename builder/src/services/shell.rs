//! What the shell scripts share: quoting, and starting a program with the
//! directory, user, limits and variables its service file gives.

use super::{Ready, Service};

/// A word for sh, giving exactly this text.
pub fn quote(w: &str) -> String {
    if !w.is_empty() && w.chars().all(|c| c.is_ascii_alphanumeric() || "/._:+@=-,%".contains(c)) { w.to_string() } else { format!("'{}'", w.replace('\'', "'\\''")) }
}

/// The parts of a word sh fills in: ~/ at its start, and a template's {arg}.
pub fn word(s: &Service, w: &str) -> String {
    let (home, rest) = home(w);
    let rest = if s.template() && rest.contains("{arg}") { rest.split("{arg}").map(|p| if p.is_empty() { String::new() } else { quote(p) }).collect::<Vec<_>>().join("\"$arg\"") } else if home && rest.is_empty() { String::new() } else { quote(rest) };
    match home {
        // The system's own ~ is root's.
        true if s.user_mode => format!("\"$HOME\"{rest}"),
        true => format!("/root{rest}"),
        false => rest,
    }
}

/// Whether a word starts at the home directory, and what follows it.
pub fn home(w: &str) -> (bool, &str) {
    match w.strip_prefix('~') {
        Some(rest) if rest.is_empty() || rest.starts_with('/') => (true, rest),
        _ => (false, w),
    }
}

pub fn words(s: &Service, argv: &[String]) -> String {
    argv.iter().map(|w| word(s, w)).collect::<Vec<_>>().join(" ")
}

/// Reads KEY=value lines as init-sv does: nothing in them is run or filled in.
fn env_file(path: &str) -> String {
    format!(
        r#"while IFS= read -r line || [ -n "$line" ]; do
	line=${{line#"${{line%%[![:space:]]*}}"}}
	case $line in ''|'#'*) continue ;; esac
	line=${{line#export }}
	key=${{line%%=*}} value=${{line#*=}}
	value=${{value#"${{value%%[![:space:]]*}}"}}
	value=${{value%"${{value##*[![:space:]]}}"}}
	case $value in '"'*'"'|"'"*"'") [ ${{#value}} -ge 2 ] && value=${{value#?}} && value=${{value%?}} ;; esac
	export "$key=$value"
done < {path} || exit 111
"#
    )
}

/// The lines before the program: who it runs as, and the env-file.
pub fn setup(s: &Service) -> String {
    let mut out = String::new();
    if let Some(u) = &s.user {
        out += &format!(
            "entry=$(getent passwd {}) || {{ echo \"there is no user \"{} >&2; exit 111; }}\nIFS=: read -r USER x uid gid x HOME SHELL <<EOF\n$entry\nEOF\nLOGNAME=$USER\nexport USER LOGNAME HOME SHELL\n",
            word(s, u),
            word(s, u)
        );
    }
    if let Some(f) = &s.env_file {
        out += &env_file(&word(s, f));
    }
    out
}

/// The words before the program that give it its limits, directory, user
/// and variables. They run in this order, each replacing itself with the
/// next, so the program keeps the process.
pub fn prefix(s: &Service) -> String {
    let mut out = String::new();
    let mut limits = vec![];
    limits.extend(s.max_open_files.map(|n| format!("--nofile={n}")));
    limits.extend(s.max_processes.map(|n| format!("--nproc={n}")));
    if !limits.is_empty() {
        out += &format!("prlimit {} ", limits.join(" "));
    }
    if let Some(n) = s.nice {
        out += &format!("nice -n {n} ");
    }
    out += &format!("env --chdir={} ", directory(s));
    match (&s.user, &s.group) {
        (Some(_), None) => out += "setpriv --reuid=\"$uid\" --regid=\"$gid\" --init-groups ",
        (Some(_), Some(g)) => out += &format!("setpriv --reuid=\"$uid\" --regid={} --init-groups ", word(s, g)),
        (None, Some(g)) => out += &format!("setpriv --regid={0} --groups={0} ", word(s, g)),
        (None, None) => {}
    }
    if !s.env.is_empty() {
        out += "env ";
        for (k, v) in &s.env {
            out += &format!("{} ", word(s, &format!("{k}={v}")));
        }
    }
    out
}

fn directory(s: &Service) -> String {
    match &s.working_dir {
        Some(d) => word(s, d),
        None if s.user.is_some() || s.user_mode => "\"$HOME\"".into(),
        None => "/".into(),
    }
}

/// The test that says a service is ready, where something has to look.
pub fn check(s: &Service) -> Option<String> {
    match &s.ready {
        Ready::File(p) => Some(format!("[ -e {} ]", word(s, p))),
        Ready::Bus(n) => {
            let bus = if s.user_mode { "--session" } else { "--system" };
            Some(format!("dbus-send {bus} --print-reply --dest=org.freedesktop.DBus /org/freedesktop/DBus org.freedesktop.DBus.NameHasOwner {} 2>/dev/null | grep -q 'boolean true'", quote(&format!("string:{n}"))))
        }
        _ => None,
    }
}

/// Look from the background until the check passes, then say so on fd 4.
/// It gives up with the start timeout: fd 4 closes and the start fails.
pub fn poll(s: &Service) -> String {
    let Some(check) = check(s) else { return String::new() };
    let tries = if s.start_timeout > 0.0 { format!("[ $i -lt {} ]", (s.start_timeout * 10.0) as u64) } else { "true".into() };
    format!("(\n\t(\n\t\ti=0\n\t\twhile {tries}; do\n\t\t\tif {check}; then echo ready >&4; exit; fi\n\t\t\tsleep 0.1\n\t\t\ti=$((i + 1))\n\t\tdone\n\t) </dev/null >/dev/null 2>&1 &\n)\nexec 4>&-\n")
}

/// A forking daemon under an init that can't follow one: start it, then stay
/// as long as the process in its pidfile does, passing signals on. `stop` is
/// what runs for TERM.
pub fn follow(s: &Service, start: &str, pidfile: &str, stop: Option<&str>) -> String {
    format!(
        "rm -f {pidfile}\n({start}) || exit\nuntil [ -s {pidfile} ]; do sleep 0.1; done\nread -r pid _ <{pidfile}\n{}while kill -0 \"$pid\" 2>/dev/null; do\n\tsleep 1 &\n\twait $!\ndone\n",
        traps(s, stop)
    )
}

/// A daemon with a stop command under an init that only sends signals: a shell
/// stays in its place, and runs the command for TERM.
pub fn attend(s: &Service, start: &str, stop: &str) -> String {
    // In the background a shell takes a program's input, and has it ignore two signals.
    let (keep, give) = if s.console { ("exec 9<&0\n", " <&9 9<&-") } else { ("", "") };
    format!(
        "{keep}env --default-signal=INT,QUIT {start}{give} &\npid=$!\necho $pid >main.pid\n{}while :; do\n\twait \"$pid\"\n\tcode=$?\n\tkill -0 \"$pid\" 2>/dev/null || exit $code\ndone\n",
        traps(s, Some(stop))
    )
}

/// What the shell in a daemon's place does with the signals it gets. A stop
/// command that fails leaves it to the signal.
fn traps(s: &Service, stop: Option<&str>) -> String {
    let sig = &s.stop_signal;
    let mut out = match stop {
        Some(stop) => format!("stop() {{\n(\nexport MAINPID=\"$pid\"\nexec {stop}\n) || kill -{sig} \"$pid\"\n}}\ntrap stop TERM\n"),
        None => format!("trap 'kill -{sig} \"$pid\"' TERM\n"),
    };
    let mut others = vec!["HUP", "INT", "QUIT", "USR1", "USR2", "ALRM"];
    if let Some(r) = s.reload_signal.as_deref().filter(|r| *r != "TERM" && !others.contains(r)) {
        others.push(r);
    }
    out += &format!("for sig in {}; do trap \"kill -$sig $pid\" \"$sig\"; done\n", others.join(" "));
    out
}
