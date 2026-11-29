//! Repo databases: what a repo offers (name.db, a gzipped tar of `desc` files).

use crate::pacman::parse_desc;
use crate::pkginfo::Package;
use anyhow::{Context, Result};
use std::io::Read;
use std::path::Path;

/// A package a repo offers.
#[derive(Debug, Clone)]
pub struct SyncPkg {
    pub repo: String,
    pub pkg: Package,
    pub filename: String,
    pub csize: u64,
    pub sha256: String,
}

pub fn read(repo: &str, path: &Path) -> Result<Vec<SyncPkg>> {
    let mut out = vec![];
    for e in crate::pkgfile::archive(path).with_context(|| format!("reading the {repo} database"))?.entries()? {
        let mut e = e?;
        let name = e.path()?.to_string_lossy().to_string();
        if !name.ends_with("/desc") {
            continue;
        }
        let mut text = String::new();
        e.read_to_string(&mut text)?;
        out.push(from_desc(repo, &text));
    }
    out.sort_by(|a, b| a.pkg.name.cmp(&b.pkg.name));
    Ok(out)
}

pub fn from_desc(repo: &str, text: &str) -> SyncPkg {
    let mut pkg = parse_desc(text);
    // A repo desc has no install reason; whether it's explicit is decided at install.
    pkg.explicit = false;
    pkg.repo = repo.to_string();
    let (mut filename, mut csize, mut sha256, mut isize) = ("", 0, "", 0);
    crate::pacman::desc_lines(text, |k, v, first| match k {
        "FILENAME" if first => filename = v,
        "CSIZE" if first => csize = v.parse().unwrap_or(0),
        "SHA256SUM" if first => sha256 = v,
        "ISIZE" if first => isize = v.parse().unwrap_or(0),
        _ => {}
    });
    if pkg.size == 0 {
        pkg.size = isize;
    }
    SyncPkg { repo: repo.to_string(), filename: filename.to_string(), csize, sha256: sha256.to_string(), pkg }
}

#[cfg(test)]
pub mod tests {
    use super::*;

    /// Write a repo database holding these descs to `path`.
    pub fn make_db(path: &Path, descs: &[(&str, String)]) {
        let out = std::fs::File::create(path).unwrap();
        let mut b = tar::Builder::new(flate2::write::GzEncoder::new(out, flate2::Compression::fast()));
        for (dir, desc) in descs {
            let mut h = tar::Header::new_gnu();
            h.set_size(desc.len() as u64);
            h.set_mode(0o644);
            h.set_cksum();
            b.append_data(&mut h, format!("{dir}/desc"), desc.as_bytes()).unwrap();
        }
        b.into_inner().unwrap().finish().unwrap();
    }

    #[test]
    fn reads_a_repo() {
        let dir = std::env::temp_dir().join(format!("native-syncdb-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let db = dir.join("forge.db");
        make_db(
            &db,
            &[(
                "hello-1.0-1",
                "%FILENAME%\nhello-1.0-1-x86_64.pkg.tar.zst\n\n%NAME%\nhello\n\n%VERSION%\n1.0-1\n\n%CSIZE%\n123\n\n%ISIZE%\n456\n\n%SHA256SUM%\nabc\n\n%DEPENDS%\nglibc\n".into(),
            )],
        );
        let pkgs = read("forge", &db).unwrap();
        assert_eq!(pkgs.len(), 1);
        assert_eq!(pkgs[0].filename, "hello-1.0-1-x86_64.pkg.tar.zst");
        assert_eq!((pkgs[0].csize, pkgs[0].pkg.size), (123, 456));
        assert_eq!(pkgs[0].sha256, "abc");
        assert_eq!(pkgs[0].pkg.depends, ["glibc"]);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
