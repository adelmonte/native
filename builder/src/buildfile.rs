//! A build file (package.build): bash, read by letting bash run it in a sandbox
//! and print its fields.

use anyhow::{Context, Result, bail};
use std::path::{Path, PathBuf};
use std::process::Command;

const READ: &str = include_str!("read.sh");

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
}

/// Read `file`. Its top level runs as bash, so it runs where it can change
/// nothing: the system read-only, no network, an empty /tmp.
/// The build file a path names: the file itself, or a directory's
/// package.build (PKGBUILD, where a directory still has the older name).
pub fn named(path: PathBuf) -> PathBuf {
    if !path.is_dir() {
        return path;
    }
    let file = path.join("package.build");
    if !file.exists() && path.join("PKGBUILD").exists() { path.join("PKGBUILD") } else { file }
}

pub fn read(file: &Path, arch: &str, sandbox: bool) -> Result<BuildFile> {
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
}
