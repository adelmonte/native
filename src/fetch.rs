//! Downloading repo databases and packages, and checking them: the sha256
//! the repo lists, and forge's signature.

use crate::config::{Config, Repo, in_root};
use crate::syncdb::{self, SyncPkg};
use anyhow::{Context, Result, bail};
use sha2::{Digest, Sha256};
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::Command;

/// Fetch `url` to `dest` (via a temporary file, so a failed download never
/// leaves a partial file under the real name).
fn download(url: &str, dest: &Path) -> Result<()> {
    let tmp = PathBuf::from(format!("{}.part", dest.display()));
    if let Some(path) = url.strip_prefix("file://") {
        std::fs::copy(path, &tmp).with_context(|| format!("copying {path}"))?;
    } else {
        let resp = ureq::get(url).call().with_context(|| format!("downloading {url}"))?;
        let mut out = std::fs::File::create(&tmp)?;
        std::io::copy(&mut resp.into_reader(), &mut out).with_context(|| format!("downloading {url}"))?;
    }
    std::fs::rename(&tmp, dest)?;
    Ok(())
}

/// Check a detached signature with gpgv against the configured keyring.
pub fn verify_sig(cfg: &Config, root: &Path, file: &Path, sig: &Path) -> Result<()> {
    if !cfg.verify {
        return Ok(());
    }
    let keyring = in_root(root, &cfg.keyring);
    if !keyring.exists() {
        bail!("no keyring at {}; can't check {}", keyring.display(), file.display());
    }
    let out = Command::new("gpgv").arg("--keyring").arg(&keyring).arg(sig).arg(file).output().context("running gpgv")?;
    if !out.status.success() {
        bail!("bad signature on {}: {}", file.display(), String::from_utf8_lossy(&out.stderr).trim());
    }
    Ok(())
}

pub fn sha256(path: &Path) -> Result<String> {
    let mut f = std::fs::File::open(path)?;
    let mut h = Sha256::new();
    let mut buf = vec![0u8; 1 << 16];
    loop {
        let n = f.read(&mut buf)?;
        if n == 0 {
            break;
        }
        h.update(&buf[..n]);
    }
    Ok(h.finalize().iter().map(|b| format!("{b:02x}")).collect())
}

/// Download every repo's database and return what they offer.
pub fn refresh(cfg: &Config, root: &Path) -> Result<Vec<SyncPkg>> {
    let dir = in_root(root, &cfg.repo_dir);
    std::fs::create_dir_all(&dir)?;
    let mut all = vec![];
    for r in &cfg.repos {
        let db = dir.join(format!("{}.db", r.name));
        download(&format!("{}/{}.db", r.server, r.name), &db)?;
        if cfg.verify {
            let sig = dir.join(format!("{}.db.sig", r.name));
            download(&format!("{}/{}.db.sig", r.server, r.name), &sig)?;
            verify_sig(cfg, root, &db, &sig)?;
        }
        all.extend(syncdb::read(&r.name, &db)?);
    }
    Ok(all)
}

/// The repo databases already downloaded, without refreshing.
pub fn cached(cfg: &Config, root: &Path) -> Result<Vec<SyncPkg>> {
    let dir = in_root(root, &cfg.repo_dir);
    let mut all = vec![];
    for r in &cfg.repos {
        let db = dir.join(format!("{}.db", r.name));
        if !db.exists() {
            bail!("no {} database yet; run `native update` first", r.name);
        }
        all.extend(syncdb::read(&r.name, &db)?);
    }
    Ok(all)
}

/// Download (or reuse from the cache) and check one package. Returns its path.
pub fn package(cfg: &Config, root: &Path, p: &SyncPkg) -> Result<PathBuf> {
    let repo: &Repo = cfg.repos.iter().find(|r| r.name == p.repo).context("package from an unknown repo")?;
    let dir = in_root(root, &cfg.cache_dir);
    std::fs::create_dir_all(&dir)?;
    let file = dir.join(&p.filename);
    let fresh = !file.exists() || (!p.sha256.is_empty() && sha256(&file)? != p.sha256);
    if fresh {
        download(&format!("{}/{}", repo.server, p.filename), &file)?;
    }
    if !p.sha256.is_empty() && sha256(&file)? != p.sha256 {
        let _ = std::fs::remove_file(&file);
        bail!("{}: checksum doesn't match the repo's", p.filename);
    }
    if cfg.verify {
        let sig = dir.join(format!("{}.sig", p.filename));
        if fresh || !sig.exists() {
            download(&format!("{}/{}.sig", repo.server, p.filename), &sig)?;
        }
        verify_sig(cfg, root, &file, &sig)?;
    }
    Ok(file)
}

/// A package file installed from disk, copied into the cache so undo and
/// downgrade can find it later. Returns the cached path.
pub fn keep_local(cfg: &Config, root: &Path, file: &Path) -> Result<PathBuf> {
    let dir = in_root(root, &cfg.cache_dir);
    std::fs::create_dir_all(&dir)?;
    let dest = dir.join(file.file_name().context("package file without a name")?);
    if dest != file {
        let tmp = PathBuf::from(format!("{}.part", dest.display()));
        std::fs::copy(file, &tmp).with_context(|| format!("copying {} into the cache", file.display()))?;
        std::fs::rename(&tmp, &dest)?;
    }
    Ok(dest)
}

/// A package file in a cache directory.
#[derive(Debug, Clone)]
pub struct Cached {
    pub name: String,
    pub version: String,
    pub path: PathBuf,
}

/// Split "name-ver-rel-arch.pkg.tar.zst" into name and "ver-rel".
pub fn parse_filename(file: &str) -> Option<(String, String)> {
    let stem = [".pkg.tar.zst", ".pkg.tar.xz", ".pkg.tar.gz"].iter().find_map(|ext| file.strip_suffix(ext))?;
    let mut parts = stem.rsplitn(4, '-');
    let _arch = parts.next()?;
    let rel = parts.next()?;
    let ver = parts.next()?;
    let name = parts.next()?;
    Some((name.to_string(), format!("{ver}-{rel}")))
}

/// Every package file in native's cache, and pacman's (for versions
/// downloaded before the switch).
pub fn cache_index(cfg: &Config, root: &Path) -> Vec<Cached> {
    let mut out = vec![];
    for dir in [in_root(root, &cfg.cache_dir), in_root(root, Path::new("/var/cache/pacman/pkg"))] {
        let Ok(rd) = std::fs::read_dir(&dir) else { continue };
        for e in rd.flatten() {
            let file = e.file_name().to_string_lossy().to_string();
            if let Some((name, version)) = parse_filename(&file) {
                out.push(Cached { name, version, path: e.path() });
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn filenames() {
        assert_eq!(parse_filename("libgit2-1:1.9.7-3-x86_64.pkg.tar.zst"), Some(("libgit2".into(), "1:1.9.7-3".into())));
        assert_eq!(parse_filename("sdrpp-brown-git-v1.17.r689.c4535db9-1-x86_64.pkg.tar.zst"), Some(("sdrpp-brown-git".into(), "v1.17.r689.c4535db9-1".into())));
        assert_eq!(parse_filename("x.pkg.tar.zst.sig"), None);
    }
}
