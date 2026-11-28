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
    let tmp = dest.with_extension("part");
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
