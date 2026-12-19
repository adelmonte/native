//! Daemons that come with only a systemd unit, which nothing here would run.
//! A package that ships one isn't installed: its PKGBUILD needs patching
//! first, to ship a service for it or leave the unit out.

use anyhow::Result;
use std::collections::HashSet;
use std::io::Read;
use std::path::{Path, PathBuf};

/// A unit a package ships whose program no service file (or scheduled job)
/// in it runs.
#[derive(Debug, PartialEq)]
pub struct Unrun {
    pub package: String,
    pub unit: String,
    pub program: String,
    /// It runs on a timer, not as a service.
    pub timer: bool,
}

pub fn is_unit(path: &str) -> bool {
    (path.starts_with("usr/lib/systemd/system/") || path.starts_with("usr/lib/systemd/user/")) && (path.ends_with(".service") || path.ends_with(".timer"))
}

/// A service file or job: a .toml under one of `dirs`.
fn is_service_file(dirs: &[PathBuf], path: &str) -> bool {
    path.ends_with(".toml") && dirs.iter().any(|d| d.to_str().is_some_and(|d| path.starts_with(&format!("{}/", d.trim_matches('/')))))
}

/// The packages in `files` (package files), checked together: a unit in one
/// counts as run when a service file in any of them runs its program.
/// Units in `grandfathered` (package, unit path) are left alone: the version
/// installed already has them.
pub fn in_packages(files: &[&Path], dirs: &[PathBuf], grandfathered: &HashSet<(String, String)>) -> Result<Vec<Unrun>> {
    if dirs.is_empty() {
        return Ok(vec![]);
    }
    let mut units: Vec<(String, String, String)> = vec![];
    let mut words: HashSet<String> = HashSet::new();
    for file in files {
        let name = crate::pkgfile::PkgFile::read(file)?.info.name;
        let mut ar = crate::pkgfile::archive(file)?;
        let mut layout = crate::pkgfile::Layout::default();
        for e in ar.entries()? {
            let mut e = e?;
            let Some(path) = layout.path(&e.path()?.to_string_lossy()) else { continue };
            let unit = is_unit(&path) && !grandfathered.contains(&(name.clone(), path.clone()));
            if !unit && !is_service_file(dirs, &path) {
                continue;
            }
            let mut text = String::new();
            if e.header().entry_type().is_file() && e.read_to_string(&mut text).is_ok() {
                if unit {
                    units.push((name.clone(), path, text));
                } else {
                    words.extend(words_of(&text));
                }
            }
        }
    }
    Ok(find(&units, &words))
}

/// Units (package, path, text) whose program none of `words` names.
fn find(units: &[(String, String, String)], words: &HashSet<String>) -> Vec<Unrun> {
    let file_name = |p: &str| p.rsplit('/').next().unwrap_or(p).to_string();
    let timers: Vec<(String, String)> = units
        .iter()
        .filter(|(_, p, _)| p.ends_with(".timer"))
        .map(|(_, p, text)| {
            let name = file_name(p);
            let service = key(text, "Timer", "Unit").unwrap_or_else(|| name.trim_end_matches(".timer").to_string() + ".service");
            (name, service)
        })
        .collect();
    let mut out: Vec<Unrun> = vec![];
    for (package, p, text) in units.iter().filter(|(_, p, _)| p.ends_with(".service")) {
        let Some(program) = key(text, "Service", "ExecStart").and_then(|e| exec_program(&e)) else { continue };
        if program.starts_with("/usr/lib/systemd/") || words.contains(&file_name(&program)) || out.iter().any(|u| u.program == program) {
            continue;
        }
        let name = file_name(p);
        let (unit, timer) = match timers.iter().find(|(_, s)| *s == name) {
            Some((t, _)) => (t.clone(), true),
            None => (name, false),
        };
        out.push(Unrun { package: package.clone(), unit, program, timer });
    }
    out
}

/// A service file's words: program paths split at '/'.
fn words_of(text: &str) -> impl Iterator<Item = String> + '_ {
    text.split(|c: char| !(c.is_alphanumeric() || "._-@+".contains(c))).filter(|w| !w.is_empty()).map(String::from)
}

/// The first `key=` in `[section]` of a unit file.
fn key(text: &str, section: &str, key: &str) -> Option<String> {
    let mut cur = "";
    for line in text.lines().map(str::trim) {
        if line.starts_with('[') && line.ends_with(']') {
            cur = &line[1..line.len() - 1];
        } else if cur == section
            && let Some((k, v)) = line.split_once('=')
            && k.trim() == key
            && !v.trim().is_empty()
        {
            return Some(v.trim().to_string());
        }
    }
    None
}

/// The program of an ExecStart line, without systemd's prefixes (-@:+!).
fn exec_program(exec: &str) -> Option<String> {
    let first = exec.split_whitespace().next()?.trim_start_matches(['-', '@', ':', '+', '!']);
    (!first.is_empty()).then(|| first.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::pkgfile::tests::make_pkg;

    fn dirs() -> Vec<PathBuf> {
        ["/usr/lib/supervisor", "/etc/supervisor", "/etc/schedule-daemon"].map(PathBuf::from).to_vec()
    }

    #[test]
    fn finds_daemons_no_service_runs() {
        let u = |p: &str, t: &str| (String::from("pkg"), p.to_string(), t.to_string());
        let units = [
            u("usr/lib/systemd/system/bluetooth.service", "[Unit]\nDescription=BT\n[Service]\nType=dbus\nExecStart=/usr/lib/bluetooth/bluetoothd\n"),
            u("usr/lib/systemd/system/foo.service", "[Service]\nExecStart=-/usr/bin/food --flag\n"),
            u("usr/lib/systemd/system/clean.service", "[Service]\nType=oneshot\nExecStart=/usr/bin/foo-clean\n"),
            u("usr/lib/systemd/system/clean.timer", "[Timer]\nOnCalendar=daily\n"),
            u("usr/lib/systemd/system/helper.service", "[Service]\nExecStart=/usr/lib/systemd/systemd-helper\n"),
        ];
        let words: HashSet<String> = words_of("run = \"/usr/lib/bluetooth/bluetoothd -n\"\n").collect();
        assert_eq!(
            find(&units, &words),
            [
                Unrun { package: "pkg".into(), unit: "foo.service".into(), program: "/usr/bin/food".into(), timer: false },
                Unrun { package: "pkg".into(), unit: "clean.timer".into(), program: "/usr/bin/foo-clean".into(), timer: true },
            ]
        );
    }

    #[test]
    fn reads_units_and_services_from_package_files() {
        let dir = std::env::temp_dir().join(format!("native-services-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let bare = make_pkg(&dir, "pkgname = foo\npkgver = 1-1\n", None, &[("usr/lib/systemd/system/food.service", Some(b"[Service]\nExecStart=/usr/bin/food\n"))]);
        let serviced = make_pkg(
            &dir,
            "pkgname = bar\npkgver = 1-1\n",
            None,
            &[("usr/lib/systemd/system/bard.service", Some(b"[Service]\nExecStart=/usr/bin/bard\n")), ("usr/lib/supervisor/bard.toml", Some(b"run = \"/usr/bin/bard\"\n"))],
        );
        let none = HashSet::new();
        let got = in_packages(&[&bare, &serviced], &dirs(), &none).unwrap();
        assert_eq!(got.len(), 1);
        assert_eq!((got[0].package.as_str(), got[0].unit.as_str()), ("foo", "food.service"));
        let old: HashSet<(String, String)> = [("foo".to_string(), "usr/lib/systemd/system/food.service".to_string())].into();
        assert!(in_packages(&[&bare], &dirs(), &old).unwrap().is_empty(), "a unit the installed version had already is left alone");
        assert!(in_packages(&[&bare], &[], &none).unwrap().is_empty());
        let _ = std::fs::remove_dir_all(&dir);
    }
}

