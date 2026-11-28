//! Reading pacman's local database (/var/lib/pacman/local) and log, so native
//! can mirror what pacman installed until native does the installing itself.

use crate::pkginfo::Package;
use anyhow::{Context, Result};
use std::collections::BTreeMap;
use std::path::Path;

/// Every package in a pacman local database directory.
pub fn read_local(dir: &Path) -> Result<Vec<Package>> {
    let mut pkgs = vec![];
    for e in std::fs::read_dir(dir).with_context(|| format!("reading {}", dir.display()))? {
        let e = e?;
        let desc = e.path().join("desc");
        if !desc.is_file() {
            continue;
        }
        let mut p = parse_desc(&std::fs::read_to_string(&desc)?);
        if let Ok(files) = std::fs::read_to_string(e.path().join("files")) {
            parse_files(&files, &mut p);
        }
        pkgs.push(p);
    }
    pkgs.sort_by(|a, b| a.name.cmp(&b.name));
    Ok(pkgs)
}

/// `%KEY%` sections, each followed by one value per line, ended by a blank line.
fn sections(text: &str) -> BTreeMap<&str, Vec<&str>> {
    let mut out: BTreeMap<&str, Vec<&str>> = BTreeMap::new();
    let mut key = None;
    for line in text.lines() {
        if line.len() > 2 && line.starts_with('%') && line.ends_with('%') {
            key = Some(&line[1..line.len() - 1]);
            out.entry(key.unwrap()).or_default();
        } else if line.is_empty() {
            key = None;
        } else if let Some(k) = key {
            out.entry(k).or_default().push(line);
        }
    }
    out
}

pub fn parse_desc(text: &str) -> Package {
    let s = sections(text);
    let one = |k: &str| s.get(k).and_then(|v| v.first()).map(|v| v.to_string()).unwrap_or_default();
    let many = |k: &str| s.get(k).map(|v| v.iter().map(|x| x.to_string()).collect()).unwrap_or_default();
    let num = |k: &str| one(k).parse().unwrap_or(0);
    Package {
        name: one("NAME"),
        version: one("VERSION"),
        base: one("BASE"),
        description: one("DESC"),
        url: one("URL"),
        arch: one("ARCH"),
        build_date: num("BUILDDATE"),
        install_date: num("INSTALLDATE"),
        packager: one("PACKAGER"),
        size: num("SIZE"),
        // pacman writes REASON 1 for dependencies and leaves it out for explicit installs.
        explicit: one("REASON") != "1",
        repo: one("INSTALLED_DB"),
        licenses: many("LICENSE"),
        groups: many("GROUPS"),
        depends: many("DEPENDS"),
        optdepends: many("OPTDEPENDS"),
        provides: many("PROVIDES"),
        conflicts: many("CONFLICTS"),
        replaces: many("REPLACES"),
        files: vec![],
        backup: vec![],
    }
}

fn parse_files(text: &str, p: &mut Package) {
    let s = sections(text);
    p.files = s.get("FILES").map(|v| v.iter().map(|x| x.to_string()).collect()).unwrap_or_default();
    p.backup = s
        .get("BACKUP")
        .map(|v| v.iter().filter_map(|l| l.split_once('\t')).map(|(f, h)| (f.to_string(), h.to_string())).collect())
        .unwrap_or_default();
}

/// Write one package into a pacman local database, replacing any other
/// version of it, so pacman (and anything reading its database) still sees
/// what native installed.
#[cfg(test)]
pub fn write_local(dir: &Path, p: &Package) -> Result<()> {
    write_local_with(dir, p, &[])
}

/// The same, with extra files (mtree, install) in the entry. The entry is
/// written beside the database and renamed in, so it's never seen half done.
pub fn write_local_with(dir: &Path, p: &Package, extra: &[(&str, &[u8])]) -> Result<()> {
    // pacman refuses a local database without this.
    let marker = dir.join("ALPM_DB_VERSION");
    if !marker.exists() {
        std::fs::create_dir_all(dir)?;
        std::fs::write(&marker, "9\n")?;
    }
    let parent = dir.parent().context("pacman's database has no parent directory")?;
    let pdir = parent.join(format!(".native-entry-{}", p.name));
    let _ = std::fs::remove_dir_all(&pdir);
    std::fs::create_dir_all(&pdir)?;
    let mut d = String::new();
    let mut one = |k: &str, v: &str| {
        if !v.is_empty() {
            d += &format!("%{k}%\n{v}\n\n");
        }
    };
    one("NAME", &p.name);
    one("VERSION", &p.version);
    one("BASE", &p.base);
    one("DESC", &p.description);
    one("URL", &p.url);
    one("ARCH", &p.arch);
    one("BUILDDATE", &p.build_date.to_string());
    one("INSTALLDATE", &p.install_date.to_string());
    one("PACKAGER", &p.packager);
    one("SIZE", &p.size.to_string());
    if !p.explicit {
        one("REASON", "1");
    }
    for (k, list) in [
        ("LICENSE", &p.licenses),
        ("GROUPS", &p.groups),
        ("DEPENDS", &p.depends),
        ("OPTDEPENDS", &p.optdepends),
        ("PROVIDES", &p.provides),
        ("CONFLICTS", &p.conflicts),
        ("REPLACES", &p.replaces),
    ] {
        if !list.is_empty() {
            d += &format!("%{k}%\n{}\n\n", list.join("\n"));
        }
    }
    d += "%VALIDATION%\npgp\n\n";
    // pacman looks paths up by binary search: the list has to be sorted.
    let mut files = p.files.clone();
    files.sort();
    files.dedup();
    let mut f = format!("%FILES%\n{}\n\n", files.join("\n"));
    if !p.backup.is_empty() {
        let b: Vec<String> = p.backup.iter().map(|(path, h)| format!("{path}\t{h}")).collect();
        f += &format!("%BACKUP%\n{}\n\n", b.join("\n"));
    }
    std::fs::write(pdir.join("desc"), d)?;
    std::fs::write(pdir.join("files"), f)?;
    for (name, data) in extra {
        std::fs::write(pdir.join(name), data)?;
    }
    let dest = dir.join(format!("{}-{}", p.name, p.version));
    // A reinstall: the same name is taken, so the old entry steps aside first.
    let aside = parent.join(format!(".native-old-{}", p.name));
    let _ = std::fs::remove_dir_all(&aside);
    if dest.exists() {
        std::fs::rename(&dest, &aside)?;
    }
    remove_local(dir, &p.name)?;
    std::fs::rename(&pdir, &dest)?;
    let _ = std::fs::remove_dir_all(&aside);
    Ok(())
}

/// Remove every version of a package from a pacman local database.
/// Change a package's install reason in its entry, leaving the rest as it is.
pub fn set_reason(dir: &Path, name: &str, version: &str, explicit: bool) -> Result<()> {
    let desc = dir.join(format!("{name}-{version}")).join("desc");
    let text = std::fs::read_to_string(&desc)?;
    let mut out = String::new();
    for block in text.split("\n\n").filter(|b| !b.trim().is_empty() && !b.starts_with("%REASON%")) {
        out += block.trim_matches('\n');
        out += "\n\n";
    }
    if !explicit {
        out += "%REASON%\n1\n\n";
    }
    let tmp = desc.with_extension("native-new");
    std::fs::write(&tmp, out)?;
    std::fs::rename(&tmp, &desc)?;
    Ok(())
}

pub fn remove_local(dir: &Path, name: &str) -> Result<()> {
    let Ok(rd) = std::fs::read_dir(dir) else { return Ok(()) };
    for e in rd.flatten() {
        let desc = e.path().join("desc");
        if let Ok(text) = std::fs::read_to_string(&desc)
            && parse_desc(&text).name == name
        {
            std::fs::remove_dir_all(e.path())?;
        }
    }
    Ok(())
}

/// Append lines to pacman's log in its own format, so the log stays
/// continuous for pacman, paclog and anything else that reads it.
pub fn log(root: &Path, tag: &str, line: &str) {
    use std::io::Write;
    let path = root.join("var/log/pacman.log");
    let Ok(mut f) = std::fs::OpenOptions::new().append(true).create(true).open(&path) else { return };
    let _ = writeln!(f, "[{}] [{tag}] {line}", local_time());
}

/// Now, as pacman writes it: 2026-11-28T00:45:12-0500.
fn local_time() -> String {
    // SAFETY: localtime_r and strftime with valid pointers and a sized buffer.
    unsafe {
        let t = libc::time(std::ptr::null_mut());
        let mut tm: libc::tm = std::mem::zeroed();
        libc::localtime_r(&t, &mut tm);
        let mut buf = [0u8; 64];
        let n = libc::strftime(buf.as_mut_ptr() as *mut libc::c_char, buf.len(), c"%Y-%m-%dT%H:%M:%S%z".as_ptr(), &tm);
        String::from_utf8_lossy(&buf[..n]).into_owned()
    }
}

/// One package change from pacman.log.
#[derive(Debug, PartialEq)]
pub struct LogEntry {
    pub time: String,
    pub action: String,
    pub package: String,
    pub old: Option<String>,
    pub new: Option<String>,
}

/// The package changes in a pacman.log: installed, upgraded, downgraded,
/// reinstalled and removed lines, oldest first.
pub fn read_log(text: &str) -> Vec<LogEntry> {
    text.lines().filter_map(parse_log_line).collect()
}

fn parse_log_line(line: &str) -> Option<LogEntry> {
    // [2026-11-24T17:30:59-0500] [ALPM] upgraded firefox (161.0-1 -> 161.0-1.1)
    let time = line.strip_prefix('[')?.split(']').next()?.to_string();
    let rest = line.split_once("] [ALPM] ")?.1;
    let (action, rest) = rest.split_once(' ')?;
    if !["installed", "upgraded", "downgraded", "reinstalled", "removed"].contains(&action) {
        return None;
    }
    let (package, vers) = rest.split_once(" (")?;
    let vers = vers.strip_suffix(')')?;
    let (old, new) = match vers.split_once(" -> ") {
        Some((o, n)) => (Some(o.to_string()), Some(n.to_string())),
        None if action == "removed" => (Some(vers.to_string()), None),
        None => (None, Some(vers.to_string())),
    };
    Some(LogEntry { time, action: action.to_string(), package: package.to_string(), old, new })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_desc() {
        let p = parse_desc(
            "%NAME%\nbash\n\n%VERSION%\n5.3.20-2\n\n%BASE%\nbash\n\n%REASON%\n1\n\n%DEPENDS%\nreadline\nlibreadline.so=8-64\nglibc\n\n%OPTDEPENDS%\nbash-completion: for tab completion\n\n%PROVIDES%\nsh\n",
        );
        assert_eq!(p.name, "bash");
        assert_eq!(p.version, "5.3.20-2");
        assert!(!p.explicit);
        assert_eq!(p.depends, ["readline", "libreadline.so=8-64", "glibc"]);
        assert_eq!(p.provides, ["sh"]);
        assert!(parse_desc("%NAME%\nfoo\n\n%VERSION%\n1-1\n").explicit);
    }

    #[test]
    fn writes_what_it_reads() {
        let dir = std::env::temp_dir().join(format!("native-pacman-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let p = Package {
            name: "hello".into(),
            version: "1.0-1".into(),
            base: "hello".into(),
            explicit: false,
            depends: vec!["glibc".into(), "libfoo.so=1-64".into()],
            files: vec!["etc/".into(), "etc/hello.conf".into()],
            backup: vec![("etc/hello.conf".into(), "abc".into())],
            ..Default::default()
        };
        write_local(&dir, &p).unwrap();
        let back = read_local(&dir).unwrap();
        assert_eq!(back.len(), 1);
        assert_eq!(back[0].depends, p.depends);
        assert_eq!(back[0].files, p.files);
        assert_eq!(back[0].backup, p.backup);
        assert!(!back[0].explicit);
        let newer = Package { version: "1.1-1".into(), ..p };
        write_local(&dir, &newer).unwrap();
        let back = read_local(&dir).unwrap();
        assert_eq!((back.len(), back[0].version.as_str()), (1, "1.1-1"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn writes_log_lines_pacman_can_read() {
        let dir = std::env::temp_dir().join(format!("spm-pacman-log-{}", std::process::id()));
        std::fs::create_dir_all(dir.join("var/log")).unwrap();
        log(&dir, "ALPM", "upgraded foo (1:1.0-1 -> 1:1.1-1)");
        log(&dir, "ALPM", "removed bar (2-1)");
        let text = std::fs::read_to_string(dir.join("var/log/pacman.log")).unwrap();
        let e = read_log(&text);
        assert_eq!(e.len(), 2);
        assert_eq!((e[0].old.as_deref(), e[0].new.as_deref()), (Some("1:1.0-1"), Some("1:1.1-1")));
        assert!(e[0].time.len() == 24 && e[0].time.contains('T'), "{}", e[0].time);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn reads_log() {
        let log = "[2026-11-24T17:30:59-0500] [ALPM] upgraded firefox (161.0-1 -> 161.0-1.1)\n\
                   [2026-11-13T02:38:44-0500] [ALPM] removed libcloudproviders (0.4.2-1)\n\
                   [2026-11-13T02:38:44-0500] [PACMAN] Running 'pacman -Rns libcloudproviders'\n\
                   [2026-11-14T10:00:00-0500] [ALPM] installed gzdoom (4.14.2-1)\n\
                   [2026-11-14T10:00:01-0500] [ALPM] transaction completed\n";
        let e = read_log(log);
        assert_eq!(e.len(), 3);
        assert_eq!(e[0].action, "upgraded");
        assert_eq!(e[0].old.as_deref(), Some("161.0-1"));
        assert_eq!(e[0].new.as_deref(), Some("161.0-1.1"));
        assert_eq!(e[1].old.as_deref(), Some("0.4.2-1"));
        assert_eq!(e[1].new, None);
        assert_eq!(e[2].new.as_deref(), Some("4.14.2-1"));
    }

    #[test]
    fn the_install_reason_changes_and_nothing_else() {
        let dir = std::env::temp_dir().join(format!("native-reason-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let p = Package { name: "a".into(), version: "1-1".into(), description: "thing".into(), depends: vec!["b".into()], explicit: true, ..Default::default() };
        write_local(&dir, &p).unwrap();
        set_reason(&dir, "a", "1-1", false).unwrap();
        let got = read_local(&dir).unwrap();
        assert!(!got[0].explicit);
        assert_eq!((got[0].description.as_str(), got[0].depends.as_slice()), ("thing", ["b".to_string()].as_slice()));
        set_reason(&dir, "a", "1-1", true).unwrap();
        assert!(read_local(&dir).unwrap()[0].explicit);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
