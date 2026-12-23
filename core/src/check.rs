//! Checking installed files against what the package put there: present
//! (quick), and with the package file at hand, the same content, kind,
//! permissions and link targets (full).

use crate::config::Config;
use crate::hooks::patterns_match;
use crate::pkginfo::Package;
use anyhow::Result;
use md5::{Digest, Md5};
use std::collections::BTreeSet;
use std::io::Read;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;

#[derive(Debug, PartialEq)]
pub enum Problem {
    Missing(String),
    /// Different content.
    Changed(String),
    /// Different permissions: (path, on disk, in the package).
    Mode(String, u32, u32),
    /// A file where a directory or link should be, or the other way round.
    Kind(String),
    /// A symlink pointing somewhere else: (path, on disk, in the package).
    Link(String, String, String),
    /// A config file you changed: expected, listed for information.
    Config(String),
    /// Couldn't look (no permission): not known to be wrong.
    Unreadable(String),
}

/// What's wrong with `p`'s files. `file`: its package file, for the full
/// check; without it only missing files are found.
pub fn check(cfg: &Config, root: &Path, p: &Package, file: Option<&Path>) -> Result<Vec<Problem>> {
    let skipped = |f: &str| !f.ends_with('/') && patterns_match(&cfg.skip, f);
    let configs: BTreeSet<&str> = p.backup.iter().map(|(f, _)| f.as_str()).filter(|f| !skipped(f)).collect();
    let mut out = vec![];
    for f in &p.files {
        if skipped(f) {
            continue;
        }
        let shown = format!("/{}", f.trim_end_matches('/'));
        match root.join(f.trim_end_matches('/')).symlink_metadata() {
            Ok(_) => {}
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => out.push(Problem::Missing(shown)),
            Err(_) => out.push(Problem::Unreadable(shown)),
        }
    }
    let Some(file) = file else { return Ok(out) };
    let missing: BTreeSet<String> = out.iter().filter_map(|p| if let Problem::Missing(f) | Problem::Unreadable(f) = p { Some(f.clone()) } else { None }).collect();
    let mut archive = crate::pkgfile::archive(file)?;
    let layout = crate::pkgfile::Layout;
    for e in archive.entries()? {
        let mut e = e?;
        let Some(name) = layout.path(&e.path()?.to_string_lossy()) else { continue };
        let name = name.trim_end_matches('/').to_string();
        if name.starts_with('.') || skipped(&name) || missing.contains(&format!("/{name}")) {
            continue;
        }
        let path = root.join(&name);
        let Ok(meta) = path.symlink_metadata() else { continue };
        let shown = format!("/{name}");
        let h = e.header().clone();
        match h.entry_type() {
            tar::EntryType::Directory => {
                if !meta.is_dir() && !path.is_dir() {
                    out.push(Problem::Kind(shown));
                }
            }
            tar::EntryType::Symlink => {
                let want = h.link_name()?.map(|l| l.to_string_lossy().to_string()).unwrap_or_default();
                match std::fs::read_link(&path) {
                    Ok(have) if have.to_string_lossy() == want => {}
                    // A link shipped to /dev/null is a placeholder for you to point somewhere.
                    Ok(_) if want == "/dev/null" => out.push(Problem::Config(shown)),
                    Ok(have) => out.push(Problem::Link(shown, have.to_string_lossy().to_string(), want)),
                    Err(_) => out.push(Problem::Kind(shown)),
                }
            }
            tar::EntryType::Regular | tar::EntryType::Continuous => {
                if !meta.is_file() {
                    out.push(Problem::Kind(shown));
                    continue;
                }
                let config = configs.contains(name.as_str()) || patterns_match(&cfg.keep, &name);
                let mut want = Md5::new();
                let mut buf = vec![0u8; 1 << 16];
                loop {
                    let n = e.read(&mut buf)?;
                    if n == 0 {
                        break;
                    }
                    want.update(&buf[..n]);
                }
                let want: String = want.finalize().iter().map(|b| format!("{b:02x}")).collect();
                let (have, mode) = (meta.permissions().mode() & 0o7777, h.mode()? & 0o7777);
                match crate::tx::md5_file(&path) {
                    Err(e) if e.downcast_ref::<std::io::Error>().is_some_and(|e| e.kind() == std::io::ErrorKind::PermissionDenied) => {
                        if have != mode && !config {
                            out.push(Problem::Mode(shown.clone(), have, mode));
                        }
                        out.push(Problem::Unreadable(shown));
                        continue;
                    }
                    sum if sum.as_deref().ok() != Some(want.as_str()) => {
                        out.push(if config { Problem::Config(shown) } else { Problem::Changed(shown) });
                        continue;
                    }
                    _ => {}
                }
                if have != mode && !config {
                    out.push(Problem::Mode(shown, have, mode));
                }
            }
            _ => {}
        }
    }
    Ok(out)
}

/// The package file for an installed version, if it's in a cache.
pub fn package_file(cfg: &Config, root: &Path, p: &Package) -> Option<std::path::PathBuf> {
    crate::fetch::cache_index(cfg, root).into_iter().find(|c| c.name == p.name && c.version == p.version).map(|c| c.path)
}
