//! A build file (package.build): bash, read by letting bash run it in a sandbox
//! and print its fields.

use anyhow::{Context, Result, bail};
use std::path::{Path, PathBuf};
use std::process::Command;

const READ: &str = concat!(include_str!("choices.sh"), include_str!("read.sh"));

/// Fields in the order the build file gives them; a key can repeat.
pub type Fields = Vec<(String, String)>;

#[derive(Debug, Default, PartialEq)]
pub struct BuildFile {
    pub base: String,
    /// What holds for the whole build.
    pub fields: Fields,
    /// Each package it makes, with the fields its package function changes.
    pub packages: Vec<(String, Fields)>,
    /// The functions it defines: prepare, build, check, package, package_<name>.
    pub functions: Vec<String>,
}

impl BuildFile {
    pub fn get(&self, key: &str) -> Option<&str> {
        self.fields.iter().find(|(k, _)| k == key).map(|(_, v)| v.as_str())
    }

    /// Stop when `asked` (names, -name for without) has one its choices don't.
    pub fn has_choices(&self, asked: &str) -> Result<()> {
        let names: Vec<&str> = self.fields.iter().filter(|(k, _)| k == "choices").map(|(_, v)| v.split(':').next().unwrap_or(v).trim_start_matches('+').trim()).collect();
        match asked.split_whitespace().find(|a| !names.contains(&a.trim_start_matches('-'))) {
            Some(a) if names.is_empty() => bail!("{} has no choices, so no {}", self.base, a.trim_start_matches('-')),
            Some(a) => bail!("{} has no choice {}; there is {}", self.base, a.trim_start_matches('-'), names.join(", ")),
            None => Ok(()),
        }
    }

    /// What a first build is made without (`bootstrap_without`).
    pub fn without(&self) -> Vec<String> {
        self.fields.iter().filter(|(k, _)| k == "bootstrap_without").map(|(_, v)| v.clone()).collect()
    }

    /// The dependencies as they are for a first build: without those, and
    /// without the ones only check() needs, which doesn't run.
    pub fn first(&mut self) -> Result<()> {
        let without = self.without();
        let is = |k: &str, of: &str| k == of || k.strip_prefix(of).is_some_and(|r| r.starts_with('_'));
        let all = self.fields.iter().chain(self.packages.iter().flat_map(|(_, f)| f));
        let known: Vec<&str> = all.filter(|(k, _)| ["depends", "makedepends", "checkdepends"].iter().any(|d| is(k, d))).map(|(_, v)| bare(v)).collect();
        if let Some(w) = without.iter().find(|w| !known.contains(&w.as_str())) {
            bail!("bootstrap_without has {w}, which isn't a dependency");
        }
        let goes = |k: &str, v: &str| is(k, "checkdepends") || (is(k, "depends") || is(k, "makedepends")) && without.iter().any(|w| w == bare(v));
        self.fields.retain(|(k, v)| !goes(k, v));
        for (_, fields) in &mut self.packages {
            // A list left empty still stands in for the build's own.
            let had: Vec<String> = fields.iter().filter(|(k, v)| goes(k, v)).map(|(k, _)| k.clone()).collect();
            fields.retain(|(k, v)| !goes(k, v));
            for k in had {
                if !fields.iter().any(|(f, _)| *f == k) {
                    fields.push((k, String::new()));
                }
            }
        }
        Ok(())
    }
}

/// A dependency's name, without the version it asks for.
pub fn bare(dep: &str) -> &str {
    dep.split(['<', '>', '=']).next().unwrap_or(dep).trim()
}

/// Read `file`. Its top level runs as bash, so it runs where it can change
/// nothing: the system read-only, no network, an empty /tmp.
/// The build file a path names: the file itself, or a directory's package.build.
pub fn named(path: PathBuf) -> PathBuf {
    if path.is_dir() { path.join("package.build") } else { path }
}

pub fn read(file: &Path, arch: &str, sandbox: bool, bootstrap: bool) -> Result<BuildFile> {
    let file = file.canonicalize().with_context(|| format!("no build file at {}", file.display()))?;
    let dir = file.parent().context("a build file is in a directory")?;
    // No sandbox of its own where the caller already confines the build.
    let mut c = if sandbox {
        let mut c = Command::new("bwrap");
        c.args(["--ro-bind", "/", "/", "--dev", "/dev", "--proc", "/proc", "--tmpfs", "/tmp", "--unshare-all", "--die-with-parent", "--chdir"]).arg(dir).arg("bash");
        c
    } else {
        let mut c = Command::new("bash");
        c.current_dir(dir);
        c
    };
    let out = c
        .args(["-c", READ, "read"])
        .arg(&file)
        .env_clear()
        .env("PATH", "/usr/bin")
        .env("LC_ALL", "C.UTF-8")
        .env("CARCH", arch)
        .env("CHOST", format!("{arch}-pc-linux-gnu"))
        // Which machine or repo the package is for, where the builder says: a
        // build file may differ by it (`[[ $BUILD_FOR == ... ]]`).
        .env("BUILD_FOR", std::env::var("BUILD_FOR").unwrap_or_default())
        // 1 for a first build, of packages that need each other.
        .env("BOOTSTRAP", if bootstrap { "1" } else { "0" })
        .env("CHOICES", std::env::var("CHOICES").unwrap_or_default())
        .env("startdir", dir)
        .env("srcdir", dir.join("src"))
        .env("pkgdir", dir.join("pkg"))
        .output()
        .context("running bash")?;
    if !out.status.success() {
        bail!("{} can't be read: {}", file.display(), String::from_utf8_lossy(&out.stderr).trim());
    }
    parse(&String::from_utf8_lossy(&out.stdout))
}

fn parse(text: &str) -> Result<BuildFile> {
    let mut b = BuildFile::default();
    for line in text.lines() {
        let mut parts = line.splitn(3, '\t');
        let (Some(section), Some(key), Some(value)) = (parts.next(), parts.next(), parts.next()) else {
            continue;
        };
        match (section, key) {
            ("", "pkgbase") => b.base = value.to_string(),
            ("", "function") => b.functions.push(value.to_string()),
            ("", _) => b.fields.push((key.to_string(), value.to_string())),
            (_, "pkgname") => b.packages.push((value.to_string(), vec![])),
            _ => match b.packages.last_mut() {
                Some((name, fields)) if name == section => fields.push((key.to_string(), value.to_string())),
                _ => bail!("a field of {section} before its package"),
            },
        }
    }
    if b.base.is_empty() || b.packages.is_empty() {
        bail!("no package name in the build file");
    }
    for need in ["pkgver", "pkgrel"] {
        if b.get(need).is_none() {
            bail!("the build file sets no {need}");
        }
    }
    Ok(b)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_what_the_reader_prints() {
        let b = parse("\tpkgbase\tx\n\tpkgver\t1\n\tpkgrel\t2\n\tdepends\ta\n\tdepends\tb\nx\tpkgname\tx\nx-doc\tpkgname\tx-doc\nx-doc\tdepends\t\n").unwrap();
        assert_eq!(b.base, "x");
        assert_eq!(b.get("pkgrel"), Some("2"));
        assert_eq!(b.fields.iter().filter(|(k, _)| k == "depends").count(), 2);
        assert_eq!(b.packages[1], ("x-doc".to_string(), vec![("depends".to_string(), String::new())]));
        assert!(parse("\tpkgbase\tx\nx\tpkgname\tx\n").is_err());
    }

    #[test]
    fn choices_change_what_is_read() {
        let dir = std::env::temp_dir().join(format!("package-build-choices-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("package.build");
        std::fs::write(&file, "pkgname=foo\npkgver=1\npkgrel=1\narch=(any)\nchoices=('x11: windows on X11' '+vaapi: video')\ndepends=(glibc $(pick x11 'libx11 libxcb'))\nwith vaapi && depends+=(libva)\ntrue\npackage() { depends+=($(pick x11 '' only-without)); }\n").unwrap();
        let read = |asked: &str| {
            // The reader as read() runs it, with what's asked said here: a test can't set this process's.
            let out = Command::new("bash").args(["-c", READ, "read"]).arg(&file).env("CHOICES", asked).output().unwrap();
            assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
            parse(&String::from_utf8_lossy(&out.stdout)).unwrap()
        };
        let all = |b: &BuildFile, key: &str| b.fields.iter().filter(|(k, _)| k == key).map(|(_, v)| v.clone()).collect::<Vec<_>>().join(" ");
        let b = read("");
        assert_eq!((all(&b, "depends"), all(&b, "chosen")), ("glibc libva".into(), "vaapi".into()));
        assert_eq!(b.packages[0].1.last().unwrap().1, "only-without");
        let b = read("x11 -vaapi unknown-elsewhere");
        assert_eq!((all(&b, "depends"), all(&b, "chosen")), ("glibc libx11 libxcb".into(), "x11".into()));
        assert_eq!(all(&read("x11 -x11"), "chosen"), "vaapi", "the last word counts");
        assert!(b.has_choices("x11 -vaapi").is_ok());
        assert!(b.has_choices("wayland").unwrap_err().to_string().contains("there is x11, vaapi"));
        std::fs::write(&file, "pkgname=foo\npkgver=1\npkgrel=1\nif with typo; then :; fi\n").unwrap();
        let out = Command::new("bash").args(["-c", READ, "read"]).arg(&file).output().unwrap();
        assert!(!out.status.success() && String::from_utf8_lossy(&out.stderr).contains("with typo"));
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_first_build_needs_less() {
        let text = "\tpkgbase\tx\n\tpkgver\t1\n\tpkgrel\t1\n\tdepends\ta>=2\n\tdepends\tb\n\tmakedepends_x86_64\tc\n\tmakedepends\td\n\tcheckdepends\te\n\toptdepends\ta: for more\n\tbootstrap_without\ta\n\tbootstrap_without\tc\nx\tpkgname\tx\nx\tdepends\ta\n";
        let mut b = parse(text).unwrap();
        b.first().unwrap();
        let left: Vec<_> = b.fields.iter().filter(|(k, _)| k.contains("depends")).map(|(k, v)| format!("{k} {v}")).collect();
        assert_eq!(left, ["depends b", "makedepends d", "optdepends a: for more"]);
        assert_eq!(b.packages[0].1, [("depends".to_string(), String::new())]);
        assert!(parse(&text.replace("without\ta", "without\tzz")).unwrap().first().is_err());
    }
}
