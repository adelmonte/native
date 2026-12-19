//! Package hooks, in the alpm-hooks(5) format, so the hooks packages
//! already ship keep working: ldconfig, depmod, icon caches, schemas, ...

use anyhow::{Context, Result, bail};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Op {
    Install,
    Upgrade,
    Remove,
}

#[derive(Debug, Clone, PartialEq)]
enum Type {
    Path,
    Package,
}

#[derive(Debug, Clone)]
struct Trigger {
    ops: Vec<Op>,
    kind: Type,
    targets: Vec<String>,
}

#[derive(Debug, Clone)]
pub struct Hook {
    pub name: String,
    pub description: String,
    triggers: Vec<Trigger>,
    pre: bool,
    exec: Vec<String>,
    abort_on_fail: bool,
    needs_targets: bool,
}

/// What a transaction did, for matching hooks: package names and file paths
/// (relative, directories ending in '/'), each with its operation.
#[derive(Debug, Default)]
pub struct Changes {
    pub packages: Vec<(Op, String)>,
    pub paths: Vec<(Op, String)>,
}

pub fn parse(name: &str, text: &str) -> Result<Hook> {
    let mut h = Hook { name: name.into(), description: String::new(), triggers: vec![], pre: false, exec: vec![], abort_on_fail: false, needs_targets: false };
    let mut section = "";
    let mut when = None;
    for (n, raw) in text.lines().enumerate() {
        let line = raw.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        if line.starts_with('[') && line.ends_with(']') {
            section = &line[1..line.len() - 1];
            if section == "Trigger" {
                h.triggers.push(Trigger { ops: vec![], kind: Type::Path, targets: vec![] });
            }
            continue;
        }
        let (k, v) = match line.split_once('=') {
            Some((k, v)) => (k.trim(), v.trim()),
            None => (line, ""),
        };
        match (section, k) {
            ("Trigger", "Operation") => {
                let op = match v {
                    "Install" => Op::Install,
                    "Upgrade" => Op::Upgrade,
                    "Remove" => Op::Remove,
                    _ => bail!("{name}:{}: unknown Operation {v}", n + 1),
                };
                h.triggers.last_mut().unwrap().ops.push(op);
            }
            ("Trigger", "Type") => {
                h.triggers.last_mut().unwrap().kind = match v {
                    "Path" | "File" => Type::Path,
                    "Package" => Type::Package,
                    _ => bail!("{name}:{}: unknown Type {v}", n + 1),
                }
            }
            ("Trigger", "Target") => h.triggers.last_mut().unwrap().targets.push(v.to_string()),
            ("Action", "Description") => h.description = v.to_string(),
            ("Action", "When") => when = Some(v == "PreTransaction"),
            ("Action", "Exec") => h.exec = split_words(v).with_context(|| format!("{name}:{}", n + 1))?,
            ("Action", "AbortOnFail") => h.abort_on_fail = true,
            ("Action", "NeedsTargets") => h.needs_targets = true,
            ("Action", "Depends") => {}
            _ => bail!("{name}:{}: unexpected {k} in [{section}]", n + 1),
        }
    }
    let Some(pre) = when else { bail!("{name}: no When") };
    if h.exec.is_empty() || h.triggers.is_empty() {
        bail!("{name}: needs a [Trigger] and an Exec");
    }
    h.pre = pre;
    Ok(h)
}

/// A hook as a .toml file:
///
/// ```toml
/// description = "Updating the font cache"
/// when = "after"                       # or "before" the files change
/// run = ["/usr/bin/fc-cache", "-s"]
/// needs_targets = true                 # what matched, one a line, on its input
/// abort_on_fail = true                 # a failing "before" hook stops the change
///
/// [[trigger]]
/// on = ["install", "upgrade", "remove"]
/// paths = ["usr/share/fonts/*"]        # or packages = ["glibc"]
/// ```
pub fn parse_toml(name: &str, text: &str) -> Result<Hook> {
    let t: toml::Table = text.parse().with_context(|| format!("reading {name}"))?;
    let words = |t: &toml::Table, k: &str| -> Result<Vec<String>> {
        match t.get(k) {
            None => Ok(vec![]),
            Some(toml::Value::Array(a)) => a.iter().map(|v| v.as_str().map(String::from).with_context(|| format!("{name}: {k} is a list of strings"))).collect(),
            Some(_) => bail!("{name}: {k} is a list of strings"),
        }
    };
    let flag = |k: &str| t.get(k).and_then(|v| v.as_bool()).unwrap_or(false);
    for k in t.keys() {
        if !["description", "when", "run", "needs_targets", "abort_on_fail", "trigger"].contains(&k.as_str()) {
            bail!("{name}: unexpected {k}");
        }
    }
    let pre = match t.get("when").and_then(|v| v.as_str()) {
        Some("before") => true,
        Some("after") => false,
        _ => bail!("{name}: when is \"before\" or \"after\""),
    };
    let mut triggers = vec![];
    for tr in t.get("trigger").and_then(|v| v.as_array()).into_iter().flatten() {
        let tr = tr.as_table().with_context(|| format!("{name}: a trigger is a table"))?;
        let mut ops = vec![];
        for op in words(tr, "on")? {
            ops.push(match op.as_str() {
                "install" => Op::Install,
                "upgrade" => Op::Upgrade,
                "remove" => Op::Remove,
                _ => bail!("{name}: on has install, upgrade and remove, not {op}"),
            });
        }
        let (packages, paths) = (words(tr, "packages")?, words(tr, "paths")?);
        if ops.is_empty() || packages.is_empty() == paths.is_empty() {
            bail!("{name}: a trigger needs on, and packages or paths");
        }
        triggers.push(if paths.is_empty() { Trigger { ops, kind: Type::Package, targets: packages } } else { Trigger { ops, kind: Type::Path, targets: paths } });
    }
    let exec = words(&t, "run")?;
    if exec.is_empty() || triggers.is_empty() {
        bail!("{name}: needs a [[trigger]] and run");
    }
    Ok(Hook { name: name.into(), description: t.get("description").and_then(|v| v.as_str()).unwrap_or("").to_string(), triggers, pre, exec, abort_on_fail: flag("abort_on_fail"), needs_targets: flag("needs_targets") })
}

/// Every hook in `dirs` (inside `root`): .toml files, and .hook files in the
/// alpm-hooks format, sorted by name. A file in a later directory replaces
/// one of the same name, whichever its format; one pointing at /dev/null
/// turns that hook off.
pub fn load(root: &Path, dirs: &[PathBuf]) -> Result<Vec<Hook>> {
    let mut files: BTreeMap<String, PathBuf> = BTreeMap::new();
    for d in dirs {
        let dir = crate::config::in_root(root, d);
        let Ok(rd) = std::fs::read_dir(&dir) else { continue };
        let mut found: Vec<(String, PathBuf)> = rd.flatten().map(|e| (e.file_name().to_string_lossy().to_string(), e.path())).collect();
        // Of one hook in both formats in a directory, the .toml one.
        found.sort();
        for (name, path) in found {
            if let Some(stem) = name.strip_suffix(".hook").or_else(|| name.strip_suffix(".toml")) {
                files.insert(stem.to_string(), path);
            }
        }
    }
    let mut hooks = vec![];
    for (_, path) in files {
        if std::fs::read_link(&path).is_ok_and(|t| t == Path::new("/dev/null")) {
            continue;
        }
        let name = path.file_name().unwrap_or_default().to_string_lossy().to_string();
        let text = std::fs::read_to_string(&path).with_context(|| format!("reading {}", path.display()))?;
        hooks.push(if name.ends_with(".toml") { parse_toml(&name, &text)? } else { parse(&name, &text)? });
    }
    Ok(hooks)
}

impl Hook {
    /// The matching targets (sorted), or None if the hook doesn't fire.
    fn matches(&self, c: &Changes) -> Option<Vec<String>> {
        let mut out = vec![];
        for t in &self.triggers {
            let items = if t.kind == Type::Package { &c.packages } else { &c.paths };
            for (op, item) in items {
                if t.ops.contains(op) && patterns_match(&t.targets, item) {
                    out.push(item.clone());
                }
            }
        }
        out.sort();
        out.dedup();
        if out.is_empty() { None } else { Some(out) }
    }
}

/// Run the hooks for one side of a transaction. A failing PreTransaction hook
/// with AbortOnFail stops the transaction; other failures are reported.
pub fn run(hooks: &[Hook], pre: bool, changes: &Changes, root: &Path) -> Result<()> {
    let mut titled = false;
    for h in hooks.iter().filter(|h| h.pre == pre) {
        let Some(targets) = h.matches(changes) else { continue };
        if !titled {
            out!("");
            crate::ui::section(if pre { "Preparing" } else { "Hooks" }, "");
            titled = true;
        }
        let what = if h.description.is_empty() { &h.name } else { &h.description };
        crate::log::write("HOOK", &format!("running '{}'...", h.name));
        out!("   {} {}", crate::ui::c(crate::ui::FROST, "›"), what.trim_end_matches("..."));
        let exec = shimmed(root, &h.exec).unwrap_or_else(|| h.exec.clone());
        let mut cmd = Command::new(&exec[0]);
        cmd.args(&exec[1..]).current_dir("/").stdin(Stdio::null());
        if root != Path::new("/") {
            cmd = chrooted(root, &exec);
        }
        let input = h.needs_targets.then(|| targets.iter().map(|t| format!("{t}\n")).collect::<String>());
        let ok = match crate::ui::run_indented(cmd, 5, input) {
            Ok(ok) => ok,
            Err(e) => {
                err!("     {}: {e}", h.exec[0]);
                false
            }
        };
        if !ok {
            if pre && h.abort_on_fail {
                bail!("hook {} failed; stopping before any change", h.name);
            }
            crate::ui::warn(format!("hook {} failed", h.name));
        }
    }
    Ok(())
}

/// Bash functions standing in for systemd's commands where they're missing,
/// put ahead of install scripts and of hooks that call them: such scripts
/// enable units and create users and directories through these.
/// systemd-sysusers and systemd-tmpfiles hand over to esysusers and
/// etmpfiles; systemctl does nothing, and says nothing is running.
pub const SYSTEMD_SHIMS: &str = r#"
command -v systemctl >/dev/null 2>&1 || systemctl() {
    local a
    for a; do
        case $a in
            -*) ;;
            is-*|status) return 1 ;;
            *) return 0 ;;
        esac
    done
    return 1
}
command -v systemd-sysusers >/dev/null 2>&1 || systemd-sysusers() {
    if command -v esysusers >/dev/null 2>&1; then esysusers "$@"; fi
}
command -v systemd-tmpfiles >/dev/null 2>&1 || systemd-tmpfiles() {
    if command -v etmpfiles >/dev/null 2>&1; then etmpfiles "$@"; fi
}
command -v systemd-hwdb >/dev/null 2>&1 || systemd-hwdb() {
    if command -v udevadm >/dev/null 2>&1; then udevadm hwdb --update >/dev/null 2>&1; fi
    return 0
}
command -v systemd-detect-virt >/dev/null 2>&1 || systemd-detect-virt() {
    case " $* " in
        *" -r "*|*" --chroot "*|*" -q "*|*" --quiet "*) ;;
        *) echo none ;;
    esac
    return 1
}
"#;

const SHIMMED: [&str; 5] = ["systemctl", "systemd-sysusers", "systemd-tmpfiles", "systemd-hwdb", "systemd-detect-virt"];

/// A hook's Exec through SYSTEMD_SHIMS when it names one of those commands
/// and `root` doesn't have it.
fn shimmed(root: &Path, exec: &[String]) -> Option<Vec<String>> {
    let prog = exec.first()?;
    let name = Path::new(prog).file_name()?.to_str()?;
    if !SHIMMED.contains(&name) || (prog.starts_with('/') && crate::config::in_root(root, Path::new(prog)).exists()) {
        return None;
    }
    let mut argv = vec!["/usr/bin/bash".to_string(), "-c".to_string(), format!("{SYSTEMD_SHIMS}\n\"$0\" \"$@\""), name.to_string()];
    argv.extend(exec[1..].iter().cloned());
    Some(argv)
}

/// A command run inside `root` (needs root privileges): under bwrap,
/// which gives it /dev, /proc and /tmp, when there is one; else chroot.
pub fn chrooted(root: &Path, argv: &[String]) -> Command {
    if Path::new("/usr/bin/bwrap").exists() {
        let mut c = Command::new("bwrap");
        c.arg("--bind").arg(root).arg("/").args(["--dev", "/dev", "--proc", "/proc", "--tmpfs", "/tmp", "--die-with-parent", "--chdir", "/"]);
        // Install scripts call vercmp; an app root has none. The host's
        // (libc only) goes in through the tmpfs, last on PATH, so nothing is
        // left in the root.
        if Path::new("/usr/bin/vercmp").exists() {
            c.args(["--ro-bind", "/usr/bin/vercmp", "/tmp/.native/vercmp", "--setenv", "PATH", "/usr/local/sbin:/usr/local/bin:/usr/bin:/tmp/.native"]);
        }
        c.arg("--").args(argv);
        return c;
    }
    let mut c = Command::new("chroot");
    c.arg(root).args(argv).current_dir(root);
    c
}

/// The last pattern that matches decides; a leading '!'
/// makes a match exclude the item.
pub fn patterns_match(patterns: &[String], item: &str) -> bool {
    for p in patterns.iter().rev() {
        let (inverted, pat) = match p.strip_prefix('!') {
            Some(rest) => (true, rest),
            None => (false, p.strip_prefix('\\').unwrap_or(p)),
        };
        if glob(pat.as_bytes(), item.as_bytes()) {
            return !inverted;
        }
    }
    false
}

/// fnmatch without FNM_PATHNAME: '*' also matches '/'.
fn glob(p: &[u8], s: &[u8]) -> bool {
    match p.first() {
        None => s.is_empty(),
        Some(b'*') => (0..=s.len()).any(|i| glob(&p[1..], &s[i..])),
        Some(b'?') => !s.is_empty() && glob(&p[1..], &s[1..]),
        Some(b'[') => {
            let Some(close) = p.iter().skip(2).position(|&c| c == b']').map(|i| i + 2) else {
                return s.first() == Some(&b'[') && glob(&p[1..], &s[1..]);
            };
            let Some(&c) = s.first() else { return false };
            let (neg, set) = match p[1] {
                b'!' | b'^' => (true, &p[2..close]),
                _ => (false, &p[1..close]),
            };
            let mut hit = false;
            let mut i = 0;
            while i < set.len() {
                if i + 2 < set.len() && set[i + 1] == b'-' {
                    hit |= set[i] <= c && c <= set[i + 2];
                    i += 3;
                } else {
                    hit |= set[i] == c;
                    i += 1;
                }
            }
            hit != neg && glob(&p[close + 1..], &s[1..])
        }
        Some(b'\\') if p.len() > 1 => s.first() == Some(&p[1]) && glob(&p[2..], &s[1..]),
        Some(&c) => s.first() == Some(&c) && glob(&p[1..], &s[1..]),
    }
}

/// Split an Exec line into words, honouring quotes and backslashes (no shell).
pub fn split_words(s: &str) -> Result<Vec<String>> {
    let mut out = vec![];
    let mut cur = String::new();
    let mut in_word = false;
    let mut chars = s.chars();
    while let Some(c) = chars.next() {
        match c {
            '\'' => {
                in_word = true;
                loop {
                    match chars.next() {
                        Some('\'') => break,
                        Some(c) => cur.push(c),
                        None => bail!("unterminated ' in Exec"),
                    }
                }
            }
            '"' => {
                in_word = true;
                loop {
                    match chars.next() {
                        Some('"') => break,
                        Some('\\') => cur.push(chars.next().unwrap_or('\\')),
                        Some(c) => cur.push(c),
                        None => bail!("unterminated \" in Exec"),
                    }
                }
            }
            '\\' => {
                in_word = true;
                cur.push(chars.next().unwrap_or('\\'));
            }
            c if c.is_whitespace() => {
                if in_word {
                    out.push(std::mem::take(&mut cur));
                    in_word = false;
                }
            }
            c => {
                in_word = true;
                cur.push(c);
            }
        }
    }
    if in_word {
        out.push(cur);
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_toml_hook_is_the_hook_its_older_form_is() {
        let old = parse("f.hook", "[Trigger]\nType = Path\nOperation = Install\nOperation = Remove\nTarget = usr/share/fonts/*\n\n[Trigger]\nType = Package\nOperation = Upgrade\nTarget = glibc\n\n[Action]\nDescription = Fonts\nWhen = PostTransaction\nExec = /usr/bin/fc-cache -s 'a b'\nNeedsTargets\n").unwrap();
        let new = parse_toml(
            "f.toml",
            "description = \"Fonts\"\nwhen = \"after\"\nrun = [\"/usr/bin/fc-cache\", \"-s\", \"a b\"]\nneeds_targets = true\n\n[[trigger]]\non = [\"install\", \"remove\"]\npaths = [\"usr/share/fonts/*\"]\n\n[[trigger]]\non = [\"upgrade\"]\npackages = [\"glibc\"]\n",
        )
        .unwrap();
        assert_eq!(format!("{:?}", (&old.description, &old.triggers, old.pre, &old.exec, old.abort_on_fail, old.needs_targets)), format!("{:?}", (&new.description, &new.triggers, new.pre, &new.exec, new.abort_on_fail, new.needs_targets)));
        assert!(parse_toml("x.toml", "when = \"later\"\nrun = [\"x\"]\n").is_err());
        assert!(parse_toml("x.toml", "when = \"after\"\nrun = [\"x\"]\n[[trigger]]\non = [\"install\"]\n").is_err());
        // Of one name in both formats, the .toml; a later directory wins.
        let dir = std::env::temp_dir().join(format!("native-hooks-{}", std::process::id()));
        std::fs::create_dir_all(dir.join("a")).unwrap();
        std::fs::create_dir_all(dir.join("b")).unwrap();
        let toml = |d: &str| format!("description = \"{d}\"\nwhen = \"after\"\nrun = [\"x\"]\n[[trigger]]\non = [\"install\"]\npackages = [\"p\"]\n");
        let hook = |d: &str| format!("[Trigger]\nType = Package\nOperation = Install\nTarget = p\n[Action]\nDescription = {d}\nWhen = PostTransaction\nExec = x\n");
        std::fs::write(dir.join("a/one.hook"), hook("old one")).unwrap();
        std::fs::write(dir.join("a/one.toml"), toml("new one")).unwrap();
        std::fs::write(dir.join("a/two.toml"), toml("two a")).unwrap();
        std::fs::write(dir.join("b/two.hook"), hook("two b")).unwrap();
        let hooks = load(Path::new("/"), &[dir.join("a"), dir.join("b")]).unwrap();
        assert_eq!(hooks.iter().map(|h| h.description.as_str()).collect::<Vec<_>>(), ["new one", "two b"]);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// With HOOK_PAIRS=<dir of x.hook and x.toml pairs>: each pair is the same hook.
    #[test]
    fn converted_hooks_are_the_same_hooks() {
        let Ok(dir) = std::env::var("HOOK_PAIRS") else { return };
        let mut n = 0;
        for e in std::fs::read_dir(&dir).unwrap().flatten() {
            let name = e.file_name().to_string_lossy().to_string();
            let Some(stem) = name.strip_suffix(".hook") else { continue };
            let old = parse(&name, &std::fs::read_to_string(e.path()).unwrap()).unwrap();
            let new = parse_toml(stem, &std::fs::read_to_string(e.path().with_extension("toml")).unwrap()).unwrap();
            assert_eq!(format!("{:?}", (&old.description, &old.triggers, old.pre, &old.exec, old.abort_on_fail, old.needs_targets)), format!("{:?}", (&new.description, &new.triggers, new.pre, &new.exec, new.abort_on_fail, new.needs_targets)), "{name}");
            n += 1;
        }
        println!("{n} pairs the same");
    }

    #[test]
    fn globbing() {
        assert!(glob(b"usr/share/mime/packages/*.xml", b"usr/share/mime/packages/freedesktop.org.xml"));
        assert!(glob(b"usr/lib/modules/*/", b"usr/lib/modules/7.4.0/"));
        assert!(glob(b"usr/lib/modules/*/?*", b"usr/lib/modules/7.4.0/kernel/x.ko"));
        assert!(glob(b"usr/*", b"usr/lib/a/b"), "'*' crosses '/'");
        assert!(glob(b"lib[0-9].so", b"lib3.so") && !glob(b"lib[!0-9].so", b"lib3.so"));
        let depmod = vec!["usr/lib/modules/*/".to_string(), "!usr/lib/modules/*/?*".to_string()];
        assert!(patterns_match(&depmod, "usr/lib/modules/7.4.0/"));
        assert!(!patterns_match(&depmod, "usr/lib/modules/7.4.0/modules.dep"));
    }

    #[test]
    fn words() {
        assert_eq!(split_words("/usr/bin/ldconfig -r .").unwrap(), ["/usr/bin/ldconfig", "-r", "."]);
        assert_eq!(
            split_words("/bin/sh -c 'ln -sf a b; ln -sf \"c d\" e'").unwrap(),
            ["/bin/sh", "-c", "ln -sf a b; ln -sf \"c d\" e"]
        );
        assert_eq!(split_words(r#"echo "a \"b\"" c\ d"#).unwrap(), ["echo", "a \"b\"", "c d"]);
    }

    #[test]
    fn parses_and_matches() {
        let h = parse(
            "60-depmod.hook",
            "[Trigger]\nType = Path\nOperation = Install\nOperation = Upgrade\nOperation = Remove\nTarget = usr/lib/modules/*/\nTarget = !usr/lib/modules/*/?*\n\n[Action]\nDescription = Updating module dependencies...\nWhen = PostTransaction\nExec = /usr/share/libalpm/scripts/depmod\nNeedsTargets\n",
        )
        .unwrap();
        assert!(!h.pre && h.needs_targets);
        let c = Changes {
            packages: vec![],
            paths: vec![(Op::Install, "usr/lib/modules/7.4.0/".into()), (Op::Install, "usr/lib/modules/7.4.0/vmlinuz".into())],
        };
        assert_eq!(h.matches(&c).unwrap(), ["usr/lib/modules/7.4.0/"]);
        assert!(h.matches(&Changes::default()).is_none());
    }

    fn shim(script: &str) -> (i32, String) {
        let o = Command::new("/usr/bin/bash").arg("-c").arg(format!("{SYSTEMD_SHIMS}\n{script}")).env("PATH", "/nonexistent").output().unwrap();
        (o.status.code().unwrap_or(-1), String::from_utf8_lossy(&o.stdout).trim().to_string())
    }

    #[test]
    fn systemd_commands_stand_in_where_missing() {
        assert_eq!(shim("systemctl daemon-reload").0, 0);
        assert_eq!(shim("systemctl --no-reload enable --now foo.service").0, 0);
        assert_eq!(shim("systemctl is-active -q foo.service").0, 1, "nothing is running under systemd");
        assert_eq!(shim("systemctl --version").0, 1);
        assert_eq!(shim("systemd-sysusers foo.conf").0, 0);
        assert_eq!(shim("systemd-tmpfiles --create foo.conf").0, 0);
        assert_eq!(shim("systemd-detect-virt"), (1, "none".into()));
        assert_eq!(shim("systemd-detect-virt --chroot"), (1, String::new()));
        assert_eq!(shim("if systemctl is-enabled foo; then echo on; else echo off; fi").1, "off");
    }

    #[test]
    fn hooks_calling_missing_systemd_commands_go_through_the_shims() {
        let root = Path::new("/nonexistent-root");
        let argv = shimmed(root, &["/usr/bin/systemctl".into(), "daemon-reload".into()]).unwrap();
        assert_eq!(argv[0], "/usr/bin/bash");
        assert_eq!(&argv[3..], ["systemctl", "daemon-reload"]);
        assert!(shimmed(root, &["/usr/bin/ldconfig".into()]).is_none());
        assert!(shimmed(Path::new("/"), &["/usr/bin/bash".into()]).is_none());
    }

    #[test]
    fn every_hook_on_this_machine_parses() {
        for dir in ["/usr/share/libalpm/hooks", "/etc/native/hooks"] {
            let Ok(rd) = std::fs::read_dir(dir) else { continue };
            for e in rd.flatten() {
                let name = e.file_name().to_string_lossy().to_string();
                if name.ends_with(".hook") && !std::fs::read_link(e.path()).is_ok_and(|t| t == Path::new("/dev/null")) {
                    let text = std::fs::read_to_string(e.path()).unwrap();
                    parse(&name, &text).unwrap_or_else(|err| panic!("{name}: {err}"));
                }
            }
        }
    }
}
