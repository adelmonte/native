//! Reading pacman's local database (/var/lib/pacman/local) and log, for
//! `native import`: taking over a system pacman installed.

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

/// Each value line of a desc file with its section's key, and whether it's
/// the section's first line.
pub fn desc_lines<'a>(text: &'a str, mut f: impl FnMut(&'a str, &'a str, bool)) {
    let mut key = None;
    let mut first = false;
    for line in text.lines() {
        if line.len() > 2 && line.starts_with('%') && line.ends_with('%') {
            key = Some(&line[1..line.len() - 1]);
            first = true;
        } else if line.is_empty() {
            key = None;
        } else if let Some(k) = key {
            f(k, line, first);
            first = false;
        }
    }
}

pub fn parse_desc(text: &str) -> Package {
    let mut p = Package { explicit: true, ..Default::default() };
    desc_lines(text, |k, v, first| {
        let one = |s: &mut String| {
            if first {
                *s = v.to_string()
            }
        };
        let num = |n: &mut i64| {
            if first {
                *n = v.parse().unwrap_or(0)
            }
        };
        match k {
            "NAME" => one(&mut p.name),
            "VERSION" => one(&mut p.version),
            "BASE" => one(&mut p.base),
            "DESC" => one(&mut p.description),
            "URL" => one(&mut p.url),
            "ARCH" => one(&mut p.arch),
            "BUILDDATE" => num(&mut p.build_date),
            "INSTALLDATE" => num(&mut p.install_date),
            "PACKAGER" => one(&mut p.packager),
            "SIZE" => num(&mut p.size),
            // pacman writes REASON 1 for dependencies and leaves it out for explicit installs.
            "REASON" if first => p.explicit = v != "1",
            "INSTALLED_DB" => one(&mut p.repo),
            "LICENSE" => p.licenses.push(v.to_string()),
            "GROUPS" => p.groups.push(v.to_string()),
            "DEPENDS" => p.depends.push(v.to_string()),
            "OPTDEPENDS" => p.optdepends.push(v.to_string()),
            "PROVIDES" => p.provides.push(v.to_string()),
            "CONFLICTS" => p.conflicts.push(v.to_string()),
            "REPLACES" => p.replaces.push(v.to_string()),
            _ => {}
        }
    });
    p
}

fn parse_files(text: &str, p: &mut Package) {
    let s = sections(text);
    p.files = s.get("FILES").map(|v| v.iter().map(|x| x.to_string()).collect()).unwrap_or_default();
    p.backup = s
        .get("BACKUP")
        .map(|v| v.iter().filter_map(|l| l.split_once('\t')).map(|(f, h)| (f.to_string(), h.to_string())).collect())
        .unwrap_or_default();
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

}
