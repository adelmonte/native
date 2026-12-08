//! pacman's desc format: what the repo databases describe packages in, and
//! pacman's local database, for `native import-pacman`.

use crate::pkginfo::Package;
use anyhow::{Context, Result};
use std::path::Path;

/// The repo name imported packages are recorded under until a repo's build
/// replaces them.
pub const IMPORTED: &str = "pacman";

/// Every package in a pacman local database directory (/var/lib/pacman/local),
/// with its files, config file hashes and install script.
pub fn read_local(dir: &Path) -> Result<Vec<(Package, Option<String>)>> {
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
        p.repo = IMPORTED.into();
        let script = std::fs::read_to_string(e.path().join("install")).ok();
        pkgs.push((p, script));
    }
    pkgs.sort_by(|a, b| a.0.name.cmp(&b.0.name));
    Ok(pkgs)
}

/// A local database `files` entry: %FILES% and %BACKUP% (path, tab, md5).
fn parse_files(text: &str, p: &mut Package) {
    desc_lines(text, |k, v, _| match k {
        "FILES" => p.files.push(v.to_string()),
        "BACKUP" => {
            if let Some((f, h)) = v.split_once('\t') {
                p.backup.push((f.to_string(), h.to_string()));
            }
        }
        _ => {}
    });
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
    fn reads_a_local_database() {
        let dir = std::env::temp_dir().join(format!("native-pacman-local-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let e = dir.join("hello-1.0-1");
        std::fs::create_dir_all(&e).unwrap();
        std::fs::write(e.join("desc"), "%NAME%\nhello\n\n%VERSION%\n1.0-1\n\n%INSTALLDATE%\n1700000000\n\n").unwrap();
        std::fs::write(e.join("files"), "%FILES%\netc/\netc/hello.conf\nusr/bin/hello\n\n%BACKUP%\netc/hello.conf\t0123abcd\n\n").unwrap();
        std::fs::write(e.join("install"), "post_install() { :; }\n").unwrap();
        std::fs::create_dir_all(dir.join("ALPM_DB_VERSION.d")).unwrap();
        let got = read_local(&dir).unwrap();
        assert_eq!(got.len(), 1);
        let (p, script) = &got[0];
        assert_eq!((p.name.as_str(), p.version.as_str(), p.repo.as_str(), p.install_date), ("hello", "1.0-1", IMPORTED, 1700000000));
        assert_eq!(p.files, ["etc/", "etc/hello.conf", "usr/bin/hello"]);
        assert_eq!(p.backup, [("etc/hello.conf".to_string(), "0123abcd".to_string())]);
        assert!(script.as_deref().is_some_and(|s| s.contains("post_install")));
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
