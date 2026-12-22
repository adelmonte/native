use super::*;
use std::path::PathBuf;
use std::process::{Command, Output, Stdio};

fn service(name: &str, text: &str) -> Service {
    parse(name, false, &format!("/usr/lib/supervisor/{name}.toml"), text.parse().unwrap()).unwrap()
}

fn text<'a>(made: &'a [Made], path: &str) -> &'a str {
    match &made.iter().find(|m| m.path == path).unwrap_or_else(|| panic!("no {path} in {:?}", made.iter().map(|m| &m.path).collect::<Vec<_>>())).body {
        Body::File(t) | Body::Program(t) => t,
        Body::Link(t) => t,
    }
}

fn scratch(what: &str) -> PathBuf {
    let d = std::env::temp_dir().join(format!("package-build-services-{what}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).unwrap();
    d
}

/// Words that a shell, dinit or execline would each spoil in its own way.
const NASTY: [&str; 25] = [
    "", " ", "two words", "  lead and trail  ", "it's", "\"double\"", "'", "\"", "\\", "\\\\", "a\\b", "\\n", "$HOME", "${HOME}", "$$", "$(id)", "`id`", "%i %% %s", "#not a comment", "{ block }", "*", "a;b&c|d>e<f",
    "tab\there", "ünï", "~",
];

fn toml_list(w: &[&str]) -> String {
    toml::Value::Array(w.iter().map(|s| toml::Value::String(s.to_string())).collect()).to_string()
}

fn program_file(p: &Path, text: &str) {
    std::fs::create_dir_all(p.parent().unwrap()).unwrap();
    std::fs::write(p, text).unwrap();
    std::fs::set_permissions(p, std::fs::Permissions::from_mode(0o755)).unwrap();
}

/// A program that prints its words, two variables and its directory, NUL between them.
fn printer(dir: &Path) -> String {
    let p = dir.join("print");
    program_file(&p, "#!/bin/sh\nprintf '%s\\0' \"$#\" \"$@\" \"$ONE\" \"$TWO\" \"$PWD\"\n");
    p.display().to_string()
}

fn said(o: Output) -> Vec<String> {
    let mut v: Vec<String> = String::from_utf8_lossy(&o.stdout).split('\0').map(String::from).collect();
    assert_eq!(v.pop().as_deref(), Some(""), "{}", String::from_utf8_lossy(&o.stderr));
    v
}

/// dinit's reading of a command: words, then $names.
fn dinit_words(line: &str) -> Vec<String> {
    let (mut out, mut word, mut any, mut quoted) = (vec![], String::new(), false, false);
    let mut chars = line.chars();
    while let Some(c) = chars.next() {
        match c {
            '"' => (quoted, any) = (!quoted, true),
            '\\' => (word, any) = (word + &chars.next().unwrap().to_string(), true),
            '#' if !quoted && word.is_empty() && !any => break,
            c if c.is_whitespace() && !quoted => {
                if std::mem::take(&mut any) {
                    out.push(std::mem::take(&mut word));
                }
            }
            c => (word, any) = (word + &c.to_string(), true),
        }
    }
    assert!(!quoted);
    if any {
        out.push(word);
    }
    let filled = |w: &String| w.split("$$").map(|p| p.replace("${HOME}", "/home/me").replace("${1}", "x1")).collect::<Vec<_>>().join("$");
    out.iter().map(filled).collect()
}

/// execlineb's reading of a line without blocks.
fn execline_words(text: &str) -> Vec<String> {
    let (mut out, mut word, mut any, mut quoted) = (vec![], String::new(), false, false);
    let mut chars = text.chars();
    while let Some(c) = chars.next() {
        match c {
            '"' => (quoted, any) = (!quoted, true),
            '\\' => {
                let c = chars.next().unwrap();
                assert!(!quoted || c == '"' || c == '\\', "\\{c} is one of execline's own");
                word.push(c);
            }
            '#' if !quoted && !any => while chars.next().is_some_and(|c| c != '\n') {},
            c if c.is_whitespace() && !quoted => {
                if std::mem::take(&mut any) {
                    out.push(std::mem::take(&mut word));
                }
            }
            c => (word, any) = (word + &c.to_string(), true),
        }
    }
    out
}

/// systemd's reading of ExecStart=: quotes and C's escapes, %h, %i and %%,
/// and $names unless there is a : in front.
fn systemd_words(line: &str) -> Vec<String> {
    let plain = line.strip_prefix(':');
    let (mut out, mut word, mut any, mut quote) = (vec![], String::new(), false, None);
    let mut chars = plain.unwrap_or(line).chars();
    while let Some(c) = chars.next() {
        match c {
            '"' | '\'' if quote.is_none() && !any => (quote, any) = (Some(c), true),
            c if quote == Some(c) => quote = None,
            '\\' => {
                any = true;
                word.push(match chars.next().unwrap() {
                    'n' => '\n',
                    't' => '\t',
                    c @ ('\\' | '"' | '\'') => c,
                    c => panic!("\\{c}"),
                });
            }
            c if c.is_whitespace() && quote.is_none() => {
                if std::mem::take(&mut any) {
                    out.push(std::mem::take(&mut word));
                }
            }
            c => {
                assert!(quote.is_some() || c != ';', "a second command");
                (word, any) = (word + &c.to_string(), true);
            }
        }
    }
    assert!(quote.is_none());
    if any {
        out.push(word);
    }
    out.iter().map(|w| w.split("%%").map(|p| p.replace("%h", "/root").replace("%i", "x1")).inspect(|p| assert!(!p.contains('%'))).collect::<Vec<_>>().join("%")).collect()
}

fn exec(words: &[String]) -> Vec<String> {
    said(Command::new(&words[0]).args(&words[1..]).env("HOME", "/home/me").output().unwrap())
}

/// Start the service the way `init` would, and what the program was given.
fn started(init: &str, s: &Service, dir: &Path) -> Vec<String> {
    let made = make(init, s, &BTreeSet::new()).unwrap();
    let to = dir.join(init);
    let _ = std::fs::remove_dir_all(&to);
    write(&to, &made).unwrap();
    let run = |p: PathBuf| {
        let at = p.parent().unwrap().to_path_buf();
        let _ = std::fs::remove_file(at.join("supervise"));
        std::fs::create_dir_all(at.join("supervise")).unwrap();
        // runit's oneshots stay asleep once they're done: not here.
        program_file(&dir.join("bin/sleep"), "#!/bin/sh\n");
        let path = format!("{}:{}", dir.join("bin").display(), std::env::var("PATH").unwrap());
        said(Command::new(&p).current_dir(at).env("PATH", path).stdin(Stdio::null()).output().unwrap())
    };
    match init {
        "runit" => run(to.join(format!("etc/sv/{}/run", s.name))),
        "s6" if s.kind == Kind::Oneshot => exec(&execline_words(text(&made, &format!("usr/share/s6-rc/sources/{}/up", s.name)))),
        "s6" => run(to.join(format!("usr/share/s6-rc/sources/{}/run", s.name))),
        "systemd" => {
            let unit = text(&made, &format!("usr/lib/systemd/system/{}.service", s.name));
            let all = |key: &str| unit.lines().filter_map(|l| l.strip_prefix(&format!("{key}="))).map(systemd_words).collect::<Vec<_>>();
            let words = all("ExecStart").remove(0);
            assert!(unit.contains("\nExecStart=:") || !words.concat().contains('$'));
            let mut c = Command::new(&words[0]);
            for v in all("Environment") {
                let (k, v) = v[0].split_once('=').unwrap();
                c.env(k, v);
            }
            // EnvironmentFile= comes after Environment=.
            for v in all("EnvironmentFile") {
                for l in std::fs::read_to_string(&v[0]).unwrap().lines().filter(|l| !l.starts_with('#')) {
                    if let Some((k, v)) = l.trim().split_once('=') {
                        c.env(k, v.trim_matches('"'));
                    }
                }
            }
            said(c.args(&words[1..]).current_dir(all("WorkingDirectory").first().map_or("/", |w| &w[0])).output().unwrap())
        }
        "dinit" => {
            let line = |key: &str| text(&made, &format!("usr/lib/dinit.d/{}", s.name)).lines().find_map(|l| l.strip_prefix(&format!("{key} = ")).map(dinit_words)).unwrap();
            let mut words = line("command");
            if words[0].starts_with("/usr/lib/dinit.d/scripts/") {
                words[0] = format!("{}{}", to.display(), words[0]);
            }
            said(Command::new(&words[0]).args(&words[1..]).current_dir(&line("working-dir")[0]).output().unwrap())
        }
        _ => {
            // What openrc-run and supervise-daemon do with the variables.
            let script = to.join(format!("etc/init.d/{}", s.name));
            let harness = format!(
                "ebegin() {{ :; }}\neend() {{ return $1; }}\nRC_SVCNAME={}\n. {}\nif [ -n \"$command\" ]; then command -v start_pre >/dev/null && start_pre\neval set -- --chdir $directory $command $command_args\ncd \"$2\"; shift 2; exec \"$@\"; else start; fi\n",
                s.name,
                script.display()
            );
            said(Command::new("sh").arg("-c").arg(harness).output().unwrap())
        }
    }
}

#[test]
fn every_init_starts_the_same_words() {
    let dir = scratch("words");
    let print = printer(&dir);
    let with_newline: Vec<&str> = NASTY.iter().copied().chain(["line one\nline two\n", "\n", "a\\\nb"]).collect();
    for kind in ["daemon", "oneshot"] {
        // Without a newline dinit takes the words itself; with one it needs a script.
        for args in [&NASTY[..], &with_newline[..]] {
            let mut run = vec![print.as_str()];
            run.extend(args);
            let toml = format!("type = \"{kind}\"\nrun = {}\nworking-dir = {:?}\n[env]\nONE = {}\nTWO = {}\n", toml_list(&run), dir.display().to_string(), toml::Value::String(args[5..].concat()), toml::Value::String("$x 'y' \"z\" \\".into()));
            let s = service("t", &toml);
            let mut want = vec![args.len().to_string()];
            want.extend(args.iter().map(|a| a.to_string()));
            want.extend([args[5..].concat(), "$x 'y' \"z\" \\".into(), dir.display().to_string()]);
            for init in KNOWN {
                // A lone ~ is the home directory to init-sv too.
                let mut want = want.clone();
                want[NASTY.len()] = "/root".into();
                assert_eq!(started(init, &s, &dir), want, "{init} {kind}");
            }
        }
    }
    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn an_env_file_is_read_and_not_run() {
    let dir = scratch("env");
    let print = printer(&dir);
    std::fs::write(dir.join("vars"), "# a comment\n\n  export ONE=\"a $(id) `b` $HOME\"  \nTWO=from the file").unwrap();
    let s = service("t", &format!("run = \"{print} x\"\nenv-file = \"{}/vars\"\nenv = {{ TWO = \"from env\" }}\n", dir.display()));
    for init in INITS {
        assert_eq!(started(init, &s, &dir), ["1", "x", "a $(id) `b` $HOME", "from env", "/"], "{init}");
    }
    // systemd doesn't take `export`, which its unit says.
    std::fs::write(dir.join("vars"), "ONE=\"a b\"\nTWO=from the file").unwrap();
    assert_eq!(started("systemd", &s, &dir), ["1", "x", "a b", "from env", "/"]);
    assert!(text(&make("systemd", &s, &BTreeSet::new()).unwrap(), "usr/lib/systemd/system/t.service").contains("# env-file = "));
    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn splits_as_init_sv_does() {
    assert_eq!(split(r#"sh -c 'echo "hi there"' "x\"y\n" a\ b '' "#).unwrap(), ["sh", "-c", "echo \"hi there\"", "x\"y\\n", "a b", ""]);
    assert!(split("echo 'oops").is_err() && split("a \\").is_err());
    assert_eq!((size("512M"), size("1.5k"), size("7"), size("x")), (Some(512 << 20), Some(1536), Some(7), None));
}

#[test]
fn a_file_init_sv_refuses_is_refused() {
    for bad in ["nedds = [\"x\"]", "run = 5", "run = \"\"", "type = \"oneshot\"", "run = \"x\"\nrestart = \"maybe\"", "run = \"x\"\nready = \"fd:99\"", "run = \"x\"\ntype = \"forking\"", "needs = [\"a/b\"]", "run = \"x\"\nstop-signal = \"BLAH\"", "run = \"x\"\nenv = { A = 1 }"] {
        assert!(parse("t", false, "t", bad.parse().unwrap()).is_err(), "{bad}");
    }
    let dir = scratch("bad");
    std::fs::create_dir_all(dir.join("usr/lib/supervisor")).unwrap();
    std::fs::write(dir.join("usr/lib/supervisor/broken.toml"), "run = \n").unwrap();
    let e = format!("{:#}", add(&dir, &INITS.map(String::from)).unwrap_err());
    assert!(e.contains("/usr/lib/supervisor/broken.toml"), "{e}");
    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn every_setting_is_kept_or_named() {
    for (init, same, notes) in [("dinit", dinit::SAME, dinit::NOTES), ("openrc", openrc::SAME, openrc::NOTES), ("runit", runit::SAME, runit::NOTES), ("s6", s6::SAME, s6::NOTES), ("systemd", systemd::SAME, systemd::NOTES)] {
        for k in KEYS {
            // A note for one value (ready=notify) leaves the others the same.
            let noted = notes.iter().any(|(n, _)| n.split('=').next() == Some(k));
            assert!(same.contains(&k) || noted, "{init} says nothing about {k}");
            assert!(!(same.contains(&k) && notes.iter().any(|(n, _)| *n == k)), "{init} says both about {k}");
        }
    }
    let s = service("t", "run = \"x\"\nmemory-max = \"1G\"\nwatchdog = 5\nlisten = [\"80\"]\ngive-up-codes = [78]\n");
    for (init, path) in [("dinit", "usr/lib/dinit.d/t"), ("openrc", "etc/init.d/t"), ("runit", "etc/sv/t/run"), ("s6", "usr/share/s6-rc/sources/t/run")] {
        let made = make(init, &s, &BTreeSet::new()).unwrap();
        assert!(text(&made, path).contains("# watchdog = 5: left out\n") && text(&made, path).contains("# listen = "), "{init}");
    }
}

#[test]
fn a_default_that_is_lost_is_named_too() {
    let daemon = service("t", "run = \"x\"\n");
    for (init, path, want) in [("dinit", "usr/lib/dinit.d/t", "# log = "), ("openrc", "etc/init.d/t", "# restart = "), ("runit", "etc/sv/t/run", "# restart-limit = 5 ("), ("s6", "usr/share/s6-rc/sources/t/run", "# restart-delay-max = 30 (")] {
        assert!(text(&make(init, &daemon, &BTreeSet::new()).unwrap(), path).contains(want), "{init}");
    }
    let once = service("t", "type = \"oneshot\"\nrun = \"x\"\n");
    assert!(!text(&make("openrc", &once, &BTreeSet::new()).unwrap(), "etc/init.d/t").contains("default"));
}

#[test]
fn a_service_that_is_not_there_is_only_wanted() {
    let s = service("t", "run = \"x\"\nneeds = [\"early\", \"db\"]\nafter = [\"network\"]\n");
    let with: BTreeSet<String> = ["db".to_string()].into();
    let d = make("dinit", &s, &with).unwrap();
    assert!(text(&d, "usr/lib/dinit.d/t").contains("\ndepends-on: db\n") && !text(&d, "usr/lib/dinit.d/t").contains("depends-on: early"));
    text(&d, "usr/lib/dinit.d/t.d/needs/early");
    let six = make("s6", &s, &with).unwrap();
    text(&six, "usr/share/s6-rc/sources/t/dependencies.d/db");
    text(&six, "usr/share/s6-rc/sources/t/wants.d/needs/early");
    assert!(!six.iter().any(|m| m.path.contains("dependencies.d/early") || m.path.contains("needs/db")));
    let o = make("openrc", &s, &with).unwrap();
    assert!(text(&o, "etc/init.d/t").contains("need db; else want db") && !text(&o, "etc/init.d/t").contains("need early") && text(&o, "etc/init.d/t").contains("after net\n"));
}

#[test]
fn packages_keep_their_own_files() {
    let dir = scratch("own");
    std::fs::create_dir_all(dir.join("usr/lib/supervisor")).unwrap();
    std::fs::create_dir_all(dir.join("etc/init.d")).unwrap();
    std::fs::write(dir.join("usr/lib/supervisor/foo.toml"), "run = \"foo\"\n").unwrap();
    std::fs::write(dir.join("etc/init.d/foo"), "mine").unwrap();
    let config = add(&dir, &INITS.map(String::from)).unwrap();
    assert_eq!(std::fs::read_to_string(dir.join("etc/init.d/foo")).unwrap(), "mine");
    assert!(dir.join("usr/lib/dinit.d/foo").is_file());
    // Config files, so changes last; links and files outside etc aren't.
    assert!(config.contains(&"etc/sv/foo/run".to_string()) && config.iter().all(|c| c.starts_with("etc/sv/foo/") && !c.ends_with("supervise")));
    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn a_systemd_unit_says_the_same() {
    let with: BTreeSet<String> = ["db".to_string()].into();
    let of = |name: &str, user: bool, toml: &str| {
        let made = make("systemd", &parse(name, user, "f", toml.parse().unwrap()).unwrap(), &with).unwrap();
        let at = if user { "usr/lib/systemd/user" } else { "usr/lib/systemd/system" };
        (text(&made, &format!("{at}/{name}.service")).to_string(), made)
    };
    let has = |unit: &str, lines: &[&str]| lines.iter().for_each(|l| assert!(unit.lines().any(|u| u == *l), "no {l} in\n{unit}"));
    let (u, _) = of("t", false, "run = \"/usr/bin/t\"\nneeds = [\"early\", \"db\", \"other\", \"dbus\"]\nafter = [\"network\"]\nuser = \"me\"\nreload-signal = \"HUP\"\ngive-up-codes = [2, 78]\n");
    has(&u, &["Requires=db.service dbus.socket", "Wants=other.service", "After=db.service other.service dbus.socket network.target", "Type=exec", "ExecStart=/usr/bin/t", "User=me", "WorkingDirectory=~", "Restart=on-failure"]);
    has(&u, &["RestartSec=1", "RestartSteps=5", "RestartMaxDelaySec=30", "StartLimitBurst=6", "RestartPreventExitStatus=2 78", "ExecReload=/bin/kill -HUP $MAINPID", "KillMode=mixed", "WantedBy=multi-user.target"]);
    let (u, _) = of("t", false, "run = \"/usr/lib/init-sv/dbus-ready org.x.T /usr/bin/t\"\nready = \"fd:4\"\n");
    has(&u, &["Type=dbus", "BusName=org.x.T", "ExecStart=/usr/bin/t"]);
    has(&of("t", false, "type = \"forking\"\npidfile = \"/run/t.pid\"\nrun = \"t\"\nstop = \"t -k\"\n").0, &["Type=forking", "PIDFile=/run/t.pid", "ExecStop=t -k"]);
    has(&of("t", false, "type = \"oneshot\"\nrun = \"t\"\n").0, &["Type=oneshot", "RemainAfterExit=yes", "TimeoutStartSec=300"]);
    has(&of("t", false, "needs = [\"db\"]\n").0, &["ExecStart=/usr/bin/true", "RemainAfterExit=yes"]);
    has(&of("net", false, "run = \"n\"\nprovides = [\"network\", \"wifi\"]\nready = \"notify\"\nwatchdog = 30\n").0, &["Type=notify", "Wants=network.target", "Before=network.target", "Alias=wifi.service", "WatchdogSec=30"]);
    let (u, made) = of("t", false, "run = \"t\"\nlisten = [\"/run/t.sock\", \"udp:53\", \"631\"]\non-demand = true\nlisten-group = \"g\"\n");
    has(&u, &["Requires=t.socket", "Also=t.socket"]);
    assert!(!u.contains("WantedBy"));
    has(text(&made, "usr/lib/systemd/system/t.socket"), &["ListenStream=/run/t.sock", "ListenDatagram=53", "ListenStream=631", "SocketMode=0666", "SocketGroup=g", "WantedBy=sockets.target"]);
    has(&of("g@", false, "run = \"agetty {arg} 100%\"\nlogin-line = \"{arg}\"\nneeds = [\"x@{arg}\"]\nstop-children = false\n").0, &["ExecStart=agetty %i 100%%", "UtmpIdentifier=%i", "Wants=x@%i.service", "WantedBy=getty.target", "KillMode=process"]);
    has(&of("t", true, "run = \"~/bin/t\"\nafter = [\"network\"]\nlog = \"file\"\n").0, &["ExecStart=%h/bin/t", "WantedBy=default.target", "StandardOutput=append:%h/.t.log"]);
}

/// The bash line that passes a message on is run, with a systemd-notify of
/// our own in PATH.
#[test]
fn a_padded_pid_is_followed() {
    // Postfix pads the number in its pid file with spaces.
    let dir = scratch("follow");
    let pidfile = dir.join("pid");
    let start = format!("sh -c 'sleep 60 >/dev/null 2>&1 & printf \"%10d\\n\" $! >{0}'", pidfile.display());
    let s = service("t", "type = \"forking\"\npidfile = \"/x\"\nrun = \"t\"\n");
    let mut sh = Command::new("sh").arg("-c").arg(shell::follow(&s, &start, &pidfile.display().to_string(), None)).spawn().unwrap();
    std::thread::sleep(std::time::Duration::from_millis(1500));
    assert!(sh.try_wait().unwrap().is_none(), "it left while the daemon ran");
    let pid = std::fs::read_to_string(&pidfile).unwrap().trim().to_string();
    assert!(Command::new("kill").arg(sh.id().to_string()).status().unwrap().success());
    sh.wait().unwrap();
    assert!(!PathBuf::from(format!("/proc/{pid}")).exists(), "the daemon was left behind");
}

#[test]
fn a_message_on_a_descriptor_reaches_systemd() {
    let dir = scratch("fd");
    program_file(&dir.join("bin/systemd-notify"), &format!("#!/bin/sh\necho \"$1\" >{}/told\n", dir.display()));
    let s = service("t", &format!("run = [\"sh\", \"-c\", \"echo >&5; exec 5>&-; until [ -e {0}/told ]; do sleep 0.01; done; echo $$ >{0}/pid\"]\nready = \"fd:5\"\n", dir.display()));
    let made = make("systemd", &s, &BTreeSet::new()).unwrap();
    let unit = text(&made, "usr/lib/systemd/system/t.service");
    assert!(unit.contains("\nType=notify\nNotifyAccess=all\n"));
    let words = systemd_words(unit.lines().find_map(|l| l.strip_prefix("ExecStart=")).unwrap());
    let path = format!("{}:{}", dir.join("bin").display(), std::env::var("PATH").unwrap());
    let mut child = Command::new(&words[0]).args(&words[1..]).env("PATH", path).spawn().unwrap();
    assert!(child.wait().unwrap().success());
    assert_eq!(std::fs::read_to_string(dir.join("told")).unwrap(), "--ready\n");
    assert_eq!(std::fs::read_to_string(dir.join("pid")).unwrap().trim(), child.id().to_string());
    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn a_package_s_own_unit_wins() {
    let dir = scratch("unit");
    let units = dir.join("usr/lib/systemd/system");
    std::fs::create_dir_all(dir.join("usr/lib/supervisor")).unwrap();
    std::fs::create_dir_all(&units).unwrap();
    for (name, run) in [("foo", "foo"), ("polkitd", "sh -c 'mkdir -p /run/p; exec /usr/lib/polkitd --no-debug'"), ("bar", "/usr/bin/bar"), ("scan", "sh -c 'foo --scan'")] {
        std::fs::write(dir.join(format!("usr/lib/supervisor/{name}.toml")), format!("run = \"{run}\"\n")).unwrap();
    }
    std::fs::write(units.join("foo.service"), "mine").unwrap();
    std::fs::write(units.join("polkit.service"), "[Service]\nExecStart=-/usr/lib/polkitd\n").unwrap();
    std::fs::write(units.join("bar@.service"), "[Service]\nExecStart=/usr/bin/bar %i\n").unwrap();
    assert!(add(&dir, &INITS.map(String::from)).is_ok() && !units.join("bar.service").exists());
    assert_eq!(add(&dir, &["systemd".to_string()]).unwrap(), [""; 0]);
    assert_eq!(std::fs::read_to_string(units.join("foo.service")).unwrap(), "mine");
    assert_eq!(std::fs::read_link(units.join("polkitd.service")).unwrap(), Path::new("polkit.service"));
    assert!(units.join("bar.service").is_file() && units.join("scan.service").is_file());
    std::fs::remove_dir_all(&dir).unwrap();
}

/// Under s6 a shell runs the stop command, with the program's pid; a program
/// that ends by itself ends the shell with its code, and without the command.
#[test]
fn a_stop_command_where_only_signals_are_sent() {
    let dir = scratch("attend");
    let said = dir.join("said");
    let s = service("t", &format!("run = [\"sh\", \"-c\", \"trap 'echo int >>{0}; exit 0' INT; while :; do sleep 0.1; done\"]\nstop = \"x\"\n", said.display()));
    let start = |program: &str, stop: &str| Command::new("sh").arg("-c").arg(shell::attend(&s, program, stop)).current_dir(&dir).spawn().unwrap();
    let words = shell::words(&s, s.run.as_ref().unwrap());
    let stop = format!("sh -c 'kill -INT $MAINPID; sleep 0.5; echo cleared >>{}'", said.display());
    let mut sh = start(&words, &stop);
    std::thread::sleep(std::time::Duration::from_millis(400));
    unsafe { libc::kill(sh.id() as i32, libc::SIGTERM) };
    sh.wait().unwrap();
    assert_eq!(std::fs::read_to_string(&said).unwrap(), "int\ncleared\n");
    // A stop command that fails: the stop signal does it.
    let mut sh = start("sh -c 'trap \"exit 4\" TERM; while :; do sleep 0.1; done'", "false");
    std::thread::sleep(std::time::Duration::from_millis(400));
    unsafe { libc::kill(sh.id() as i32, libc::SIGTERM) };
    assert_eq!(sh.wait().unwrap().code(), Some(4));
    std::fs::remove_file(&said).unwrap();
    assert_eq!(start("sh -c 'exit 78'", &stop).wait().unwrap().code(), Some(78));
    assert!(!said.exists());
    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn every_init_runs_a_stop_command_and_tells_it_the_pid() {
    let none = BTreeSet::new();
    let daemon = service("t", "run = \"t\"\nstop = \"t -k\"\nstop-signal = \"INT\"\n");
    let forking = service("t", "type = \"forking\"\npidfile = \"/run/t.pid\"\nrun = \"t\"\nstop = \"t -k\"\n");
    let (d, f) = (dinit::make(&daemon, &none), dinit::make(&forking, &none));
    assert!(text(&d, "usr/lib/dinit.d/scripts/t.start").contains("echo $$ >/run/dinit-t.pid\n"));
    assert!(text(&d, "usr/lib/dinit.d/scripts/t.stop").contains("read -r MAINPID _ </run/dinit-t.pid\nexport MAINPID\n"));
    assert!(text(&f, "usr/lib/dinit.d/scripts/t.stop").contains("read -r MAINPID _ </run/t.pid\n"));
    assert!(!text(&f, "usr/lib/dinit.d/scripts/t.start").contains("$$"));
    let at = service("t@", "run = \"t {arg}\"\nstop = \"t -k\"\n");
    assert!(text(&dinit::make(&at, &none), "usr/lib/dinit.d/scripts/t.start").contains("echo $$ >/run/dinit-t@\"$arg\".pid\n"));

    let (d, f) = (runit::make(&daemon), runit::make(&forking));
    assert!(text(&d, "etc/sv/t/control/t").contains("pid=${1:-$(cat supervise/pid)}\nexport MAINPID=\"$pid\"\n"));
    assert!(text(&f, "etc/sv/t/control/t").contains("read -r MAINPID _ </run/t.pid\n"));

    let (d, f) = (s6::make(&daemon, &none), s6::make(&forking, &none));
    for made in [&d, &f] {
        assert!(text(made, "usr/share/s6-rc/sources/t/run").contains("trap stop TERM\n"));
        assert!(!made.iter().any(|m| m.path.ends_with("/down-signal")));
    }
    assert!(text(&f, "usr/share/s6-rc/sources/t/finish").contains("$(cat /run/t.pid)"));

    assert!(text(&openrc::make(&daemon), "etc/init.d/t").contains("MAINPID=$(service_get_value child_pid)\nexport MAINPID\n"));
    assert!(text(&openrc::make(&forking), "etc/init.d/t").contains("read -r MAINPID _ <\"$pidfile\"\nexport MAINPID\n"));
}
