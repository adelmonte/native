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
            for init in INITS {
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
    for (init, same, notes) in [("dinit", dinit::SAME, dinit::NOTES), ("openrc", openrc::SAME, openrc::NOTES), ("runit", runit::SAME, runit::NOTES), ("s6", s6::SAME, s6::NOTES)] {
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
