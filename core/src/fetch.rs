//! Downloading repo databases and packages, and checking them: the sha256
//! the repo lists, and forge's signature.

use crate::config::{Config, Repo, in_root};
use crate::syncdb::{self, SyncPkg};
use anyhow::{Context, Result, bail};
use sha2::{Digest, Sha256};
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::Command;

/// HTTP with timeouts: a server that stops answering fails the download
/// instead of hanging native. Slow but moving transfers are fine (the read
/// timeout is per read, not for the whole file).
pub(crate) fn http(url: &str) -> ureq::Request {
    static AGENT: std::sync::OnceLock<ureq::Agent> = std::sync::OnceLock::new();
    AGENT
        .get_or_init(|| ureq::AgentBuilder::new().timeout_connect(std::time::Duration::from_secs(10)).timeout_read(std::time::Duration::from_secs(60)).build())
        .get(url)
}

/// A download refused for the server's certificate, said plainly: the raw
/// error names only the TLS library's reason.
fn plain(e: ureq::Error, url: &str) -> anyhow::Error {
    let text = format!("{e} {e:?}");
    let host = url.split("://").nth(1).and_then(|r| r.split('/').next()).unwrap_or(url);
    if text.contains("UnknownIssuer") || text.contains("invalid peer certificate") {
        let why = if text.contains("UnknownIssuer") { "signed by an authority this machine doesn't know" } else { "not one this machine trusts" };
        return anyhow::anyhow!(
            "downloading {url}: the certificate {host} answered with is {why}. The usual cause is a network that looks into HTTPS traffic, such as a work or school firewall. Nothing was downloaded"
        );
    }
    anyhow::Error::new(e).context(format!("downloading {url}"))
}

/// Fetch `url` to `dest` (via a temporary file, so a failed download never
/// leaves a partial file under the real name).
/// Download only if the server's copy is newer than `dest`. False when unchanged.
pub(crate) fn download_if_newer(url: &str, dest: &Path) -> Result<bool> {
    if url.starts_with("file://") || !dest.exists() {
        download(url, dest)?;
        return Ok(true);
    }
    let since = dest.metadata()?.modified()?;
    let resp = match http(url).set("If-Modified-Since", &http_date(since)).call() {
        Ok(r) => r,
        Err(e) => return Err(plain(e, url)),
    };
    if resp.status() == 304 {
        return Ok(false);
    }
    let modified = resp.header("Last-Modified").and_then(parse_http_date);
    let tmp = PathBuf::from(format!("{}.part", dest.display()));
    {
        let mut out = std::fs::File::create(&tmp)?;
        std::io::copy(&mut resp.into_reader(), &mut out).with_context(|| format!("downloading {url}"))?;
        if let Some(t) = modified {
            out.set_modified(t)?;
        }
    }
    std::fs::rename(&tmp, dest)?;
    Ok(true)
}

fn http_date(t: std::time::SystemTime) -> String {
    let secs = t.duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0) as libc::time_t;
    // SAFETY: gmtime_r and strftime with valid pointers and a sized buffer.
    unsafe {
        let mut tm: libc::tm = std::mem::zeroed();
        libc::gmtime_r(&secs, &mut tm);
        let mut buf = [0u8; 64];
        let n = libc::strftime(buf.as_mut_ptr() as *mut libc::c_char, buf.len(), c"%a, %d %b %Y %H:%M:%S GMT".as_ptr(), &tm);
        String::from_utf8_lossy(&buf[..n]).to_string()
    }
}

fn parse_http_date(s: &str) -> Option<std::time::SystemTime> {
    let c = std::ffi::CString::new(s).ok()?;
    // SAFETY: strptime and timegm with valid pointers.
    unsafe {
        let mut tm: libc::tm = std::mem::zeroed();
        if libc::strptime(c.as_ptr(), c"%a, %d %b %Y %H:%M:%S GMT".as_ptr(), &mut tm).is_null() {
            return None;
        }
        let t = libc::timegm(&mut tm);
        (t > 0).then(|| std::time::UNIX_EPOCH + std::time::Duration::from_secs(t as u64))
    }
}

/// Bytes of package files downloaded so far, for progress bars.
pub static DOWNLOADED: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

struct Counting<R>(R);

impl<R: Read> Read for Counting<R> {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        let n = self.0.read(buf)?;
        DOWNLOADED.fetch_add(n as u64, std::sync::atomic::Ordering::Relaxed);
        Ok(n)
    }
}

fn download(url: &str, dest: &Path) -> Result<()> {
    let tmp = PathBuf::from(format!("{}.part", dest.display()));
    if let Some(path) = url.strip_prefix("file://") {
        let n = std::fs::copy(path, &tmp).with_context(|| format!("copying {path}"))?;
        DOWNLOADED.fetch_add(n, std::sync::atomic::Ordering::Relaxed);
    } else {
        let resp = http(url).call().map_err(|e| plain(e, url))?;
        let mut out = std::fs::File::create(&tmp)?;
        std::io::copy(&mut Counting(resp.into_reader()), &mut out).with_context(|| format!("downloading {url}"))?;
    }
    std::fs::rename(&tmp, dest)?;
    Ok(())
}

/// Check a detached signature with gpgv against the configured keyring.
pub fn verify_sig(cfg: &Config, root: &Path, file: &Path, sig: &Path) -> Result<()> {
    if !cfg.verify {
        return Ok(());
    }
    verify_with(root, &cfg.keyring, file, sig)
}

fn verify_with(root: &Path, keyring: &Path, file: &Path, sig: &Path) -> Result<()> {
    let keyring = in_root(root, keyring);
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
/// How refreshing one repo went.
pub struct RepoStatus {
    pub name: String,
    pub packages: usize,
    /// Downloaded a newer database (false: unchanged).
    pub updated: bool,
}

pub fn refresh(cfg: &Config, root: &Path) -> Result<Vec<SyncPkg>> {
    Ok(refresh_report(cfg, root, &mut |_| {})?.0)
}

/// Refresh every repo. `each` hears about each repo as it's done.
pub fn refresh_report(cfg: &Config, root: &Path, each: &mut dyn FnMut(&RepoStatus)) -> Result<(Vec<SyncPkg>, Vec<RepoStatus>)> {
    refresh_into(cfg, root, &in_root(root, &cfg.repo_dir), each)
}

/// Where `native refresh` keeps its copies of the repo databases. They're
/// for looking (what's new, how many updates wait) and never installed
/// from: installing from lists newer than the last update could take a
/// package built against libraries you don't have yet.
pub fn preview_dir(cfg: &Config, root: &Path) -> PathBuf {
    in_root(root, &cfg.repo_dir).with_file_name("preview")
}

/// Refresh the preview copies, starting from the installable ones so only
/// what changed since is downloaded.
pub fn refresh_preview(cfg: &Config, root: &Path, each: &mut dyn FnMut(&RepoStatus)) -> Result<(Vec<SyncPkg>, Vec<RepoStatus>)> {
    let main = in_root(root, &cfg.repo_dir);
    let dir = preview_dir(cfg, root);
    std::fs::create_dir_all(&dir)?;
    for name in cfg.repos.iter().map(|r| &r.name) {
        for f in [format!("{name}.index.toml"), format!("{name}.index.toml.sig")] {
            let (from, to) = (main.join(&f), dir.join(&f));
            if mtime(&from) > mtime(&to) {
                let tmp = dir.join(format!("{f}.part"));
                std::fs::copy(&from, &tmp)?;
                std::fs::File::options().write(true).open(&tmp)?.set_modified(mtime(&from).unwrap_or(std::time::UNIX_EPOCH))?;
                std::fs::rename(&tmp, &to)?;
            }
        }
    }
    refresh_into(cfg, root, &dir, each)
}

fn mtime(p: &Path) -> Option<std::time::SystemTime> {
    p.metadata().and_then(|m| m.modified()).ok()
}

/// When the repos were last checked: by `update` or by `native refresh`.
pub fn last_checked(cfg: &Config, root: &Path) -> Option<std::time::SystemTime> {
    [in_root(root, &cfg.repo_dir), preview_dir(cfg, root)].iter().filter_map(|d| mtime(&d.join(".checked"))).max()
}

/// The newest copy of each repo's database, installable or preview, and
/// whether any preview copy was newer: what's out there now, for looking.
pub fn newest(cfg: &Config, root: &Path) -> Result<(Vec<SyncPkg>, bool)> {
    let (dbs, newer) = newest_dbs(cfg, root)?;
    Ok((ruled(cfg, read_dbs(&dbs)?), newer))
}

type Dbs<'a> = Vec<(&'a str, PathBuf)>;

fn newest_dbs<'a>(cfg: &'a Config, root: &Path) -> Result<(Dbs<'a>, bool)> {
    let (main, preview) = (in_root(root, &cfg.repo_dir), preview_dir(cfg, root));
    let mut dbs = vec![];
    let mut newer = false;
    for name in cfg.repos.iter().map(|r| &r.name) {
        let f = format!("{name}.index.toml");
        let (a, b) = (main.join(&f), preview.join(&f));
        let use_preview = mtime(&b) > mtime(&a);
        newer |= use_preview;
        let db = if use_preview { b } else { a };
        if !db.exists() {
            bail!("no {name} database yet; run `native update` first");
        }
        dbs.push((name.as_str(), db));
    }
    Ok((dbs, newer))
}

fn cached_dbs<'a>(cfg: &'a Config, root: &Path) -> Result<Dbs<'a>> {
    let dir = in_root(root, &cfg.repo_dir);
    let mut dbs = vec![];
    for r in &cfg.repos {
        let db = dir.join(format!("{}.index.toml", r.name));
        if !db.exists() {
            bail!("no {} database yet; run `native update` first", r.name);
        }
        dbs.push((r.name.as_str(), db));
    }
    Ok(dbs)
}

/// Read repo databases side by side, each file once, giving each one's
/// packages by path.
fn read_each(dbs: &[&(&str, PathBuf)]) -> std::collections::HashMap<PathBuf, Result<Vec<SyncPkg>>> {
    let mut seen = std::collections::HashSet::new();
    let dbs: Vec<_> = dbs.iter().filter(|(_, db)| seen.insert(db.clone())).collect();
    std::thread::scope(|s| {
        let hs: Vec<_> = dbs.iter().map(|(name, db)| (db, s.spawn(move || syncdb::read(name, db)))).collect();
        hs.into_iter().map(|(db, h)| (db.clone(), h.join().unwrap_or_else(|_| Err(anyhow::anyhow!("reading a repo database panicked"))))).collect()
    })
}

fn gather(dbs: &Dbs, read: &mut std::collections::HashMap<PathBuf, Result<Vec<SyncPkg>>>) -> Result<Vec<SyncPkg>> {
    let mut all = vec![];
    for (_, db) in dbs {
        all.extend(read.remove(db).context("a repo database went unread")??);
    }
    Ok(all)
}

fn read_dbs(dbs: &Dbs) -> Result<Vec<SyncPkg>> {
    let mut read = read_each(&dbs.iter().collect::<Vec<_>>());
    gather(dbs, &mut read)
}

/// `newest`, and the version each name installs as now (the first in the
/// lists `cached` reads), reading a database both use only once.
pub fn newest_and_installable(cfg: &Config, root: &Path) -> (Result<(Vec<SyncPkg>, bool)>, Result<std::collections::HashMap<String, String>>) {
    let (newest, cached) = (newest_dbs(cfg, root), cached_dbs(cfg, root));
    let both: Vec<_> = newest.iter().flat_map(|(d, _)| d).chain(cached.iter().flatten()).collect();
    let mut read = read_each(&both);
    let installable = cached.and_then(|dbs| {
        let mut versions = std::collections::HashMap::new();
        for (_, db) in &dbs {
            match read.get(db).context("a repo database went unread")? {
                Ok(pkgs) => {
                    for sp in pkgs {
                        versions.entry(sp.pkg.name.clone()).or_insert_with(|| sp.pkg.version.clone());
                    }
                }
                Err(e) => bail!("{e:#}"),
            }
        }
        Ok(versions)
    });
    let newest = newest.and_then(|(dbs, newer)| Ok((ruled(cfg, gather(&dbs, &mut read)?), newer)));
    (newest, installable)
}

fn refresh_into(cfg: &Config, root: &Path, dir: &Path, each: &mut dyn FnMut(&RepoStatus)) -> Result<(Vec<SyncPkg>, Vec<RepoStatus>)> {
    std::fs::create_dir_all(dir)?;
    // One refresh at a time per directory (the hourly one and Ctrl+R can meet).
    let lock = std::fs::File::create(dir.join(".lock"))?;
    // SAFETY: flock on an open descriptor.
    if unsafe { libc::flock(std::os::fd::AsRawFd::as_raw_fd(&lock), libc::LOCK_EX) } != 0 {
        bail!("can't lock {}", dir.display());
    }
    let mut all = vec![];
    let mut report = vec![];
    for r in &cfg.repos {
        let db = dir.join(format!("{}.index.toml", r.name));
        // A repo's list is its index.toml.
        let list = format!("{}/index.toml", r.server);
        let updated = download_if_newer(&list, &db)?;
        if cfg.verify {
            let sig = dir.join(format!("{}.index.toml.sig", r.name));
            if updated || !sig.exists() {
                download(&format!("{list}.sig"), &sig)?;
            }
            verify_sig(cfg, root, &db, &sig)?;
        }
        let pkgs = syncdb::read(&r.name, &db)?;
        fetch_flags(cfg, root, &dir, r);
        let st = RepoStatus { name: r.name.clone(), packages: pkgs.len(), updated };
        each(&st);
        report.push(st);
        all.extend(pkgs);
    }
    // Softly: a repo works without the tree's list.
    if let Err(e) = crate::tree::refresh(cfg, root) {
        eprintln!("native: the official tree's list wasn't updated, the last one downloaded is used: {e:#}");
    }
    std::fs::write(dir.join(".checked"), b"")?;
    Ok((ruled(cfg, all), report))
}

/// A repo's flags.toml (what forge built each package with), signed like
/// its database. Softly: a repo without one just shows none.
fn fetch_flags(cfg: &Config, root: &Path, dir: &Path, r: &Repo) {
    let path = dir.join(format!("{}.flags.toml", r.name));
    let fresh = download_if_newer(&format!("{}/flags.toml", r.server), &path);
    if !cfg.verify || !path.exists() {
        return;
    }
    let sig = dir.join(format!("{}.flags.toml.sig", r.name));
    let checked = (|| {
        if matches!(fresh, Ok(true)) || !sig.exists() {
            download(&format!("{}/flags.toml.sig", r.server), &sig)?;
        }
        verify_sig(cfg, root, &path, &sig)
    })();
    if checked.is_err() {
        let _ = std::fs::remove_file(&path);
        let _ = std::fs::remove_file(&sig);
    }
}

/// What a forge package was built with, as forge recorded it at build time.
#[derive(Debug, Clone, Default)]
pub struct BuildFlags {
    /// The version these are for.
    pub version: String,
    /// CFLAGS, RUSTFLAGS, lto ("on"/"off"), tests ("on"/"off")...
    pub values: std::collections::BTreeMap<String, String>,
}

/// Every repo's recorded build flags, by package name (the first repo's
/// win), from the newest lists: the preview copies when `refresh` made them.
pub fn build_flags(cfg: &Config, root: &Path) -> std::collections::HashMap<String, BuildFlags> {
    let (main, preview) = (in_root(root, &cfg.repo_dir), preview_dir(cfg, root));
    let mut all = std::collections::HashMap::new();
    for r in &cfg.repos {
        let name = format!("{}.flags.toml", r.name);
        let file = if mtime(&preview.join(&name)) > mtime(&main.join(&name)) { preview.join(&name) } else { main.join(&name) };
        let Ok(text) = std::fs::read_to_string(file) else { continue };
        let Ok(table) = text.parse::<toml::Table>() else { continue };
        for (name, v) in table {
            let Some(t) = v.as_table() else { continue };
            let mut values: std::collections::BTreeMap<String, String> = t.iter().filter_map(|(k, v)| v.as_str().map(|s| (k.clone(), s.to_string()))).collect();
            let version = values.remove("version").unwrap_or_default();
            all.entry(name).or_insert(BuildFlags { version, values });
        }
    }
    all
}

pub fn cached(cfg: &Config, root: &Path) -> Result<Vec<SyncPkg>> {
    Ok(ruled(cfg, read_dbs(&cached_dbs(cfg, root)?)?))
}

/// Names, and what they provide, that `never` took out of the lists read so far.
static HIDDEN: std::sync::Mutex<std::collections::BTreeSet<String>> = std::sync::Mutex::new(std::collections::BTreeSet::new());

/// Did `never` keep a package by this name (or one providing it) out of the lists?
pub fn hidden(name: &str) -> bool {
    HIDDEN.lock().unwrap().contains(name)
}

/// The lists as `never` and `stand_in` leave them.
fn ruled(cfg: &Config, mut all: Vec<SyncPkg>) -> Vec<SyncPkg> {
    // `never`: gone from every list, so nothing can pick them, a dependency included.
    let mut hidden = HIDDEN.lock().unwrap();
    all.retain(|sp| {
        if !cfg.is_never(&sp.pkg.name) {
            return true;
        }
        hidden.insert(sp.pkg.name.clone());
        hidden.extend(sp.pkg.provides.iter().map(|p| crate::pkginfo::dep_name(p).to_string()));
        false
    });
    drop(hidden);
    for sp in &mut all {
        cfg.adapt(&mut sp.pkg);
    }
    all
}

pub fn package(cfg: &Config, root: &Path, p: &SyncPkg) -> Result<PathBuf> {
    let server = cfg.repos.iter().find(|r| r.name == p.repo).map(|r| r.server.clone()).context("package from an unknown repo")?;
    let dir = in_root(root, &cfg.cache_dir);
    std::fs::create_dir_all(&dir)?;
    let file = dir.join(&p.filename);
    let fresh = !file.exists() || (!p.sha256.is_empty() && sha256(&file)? != p.sha256);
    if fresh {
        download(&format!("{server}/{}", p.filename), &file)?;
    }
    if !p.sha256.is_empty() && sha256(&file)? != p.sha256 {
        let _ = std::fs::remove_file(&file);
        bail!("{}: checksum doesn't match the repo's", p.filename);
    }
    if cfg.verify {
        let sig = dir.join(format!("{}.sig", p.filename));
        if fresh || !sig.exists() {
            download(&format!("{server}/{}.sig", p.filename), &sig)?;
        }
        verify_with(root, &cfg.keyring, &file, &sig)?;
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

/// A package file on a [[repos]] server, current or not: forge keeps older
/// versions next to the current one, so undo and downgrade can fetch them
/// instead of native keeping them on disk.
#[derive(Debug, Clone)]
pub struct Remote {
    pub name: String,
    pub version: String,
    pub filename: String,
    pub url: String,
}

/// Every package file the [[repos]] servers have, from their directory
/// listing (file:// servers are read directly). A server without a listing
/// contributes nothing.
pub fn remote_index(cfg: &Config) -> Vec<Remote> {
    let mut out = vec![];
    for r in &cfg.repos {
        let base = r.server.trim_end_matches('/');
        let files: Vec<String> = match base.strip_prefix("file://") {
            Some(dir) => std::fs::read_dir(dir).map(|rd| rd.flatten().map(|e| e.file_name().to_string_lossy().to_string()).collect()).unwrap_or_default(),
            None => match http(&format!("{base}/")).call().ok().and_then(|r| r.into_string().ok()) {
                Some(html) => html.split("href=\"").skip(1).filter_map(|s| s.split('"').next()).map(percent_decode).collect(),
                None => vec![],
            },
        };
        for f in files {
            if let Some((name, version)) = parse_filename(&f) {
                out.push(Remote { name, version, url: format!("{base}/{f}"), filename: f });
            }
        }
    }
    out
}

fn percent_decode(s: &str) -> String {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'%'
            && let Some(v) = s.get(i + 1..i + 3).and_then(|h| u8::from_str_radix(h, 16).ok())
        {
            out.push(v);
            i += 3;
        } else {
            out.push(b[i]);
            i += 1;
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// Download a file `remote_index` found into the cache, checked against
/// forge's signature like any other package.
pub fn fetch_remote(cfg: &Config, root: &Path, r: &Remote) -> Result<PathBuf> {
    let dir = in_root(root, &cfg.cache_dir);
    std::fs::create_dir_all(&dir)?;
    let file = dir.join(&r.filename);
    if !file.exists() {
        download(&r.url, &file)?;
    }
    if cfg.verify {
        let sig = dir.join(format!("{}.sig", r.filename));
        let checked = download(&format!("{}.sig", r.url), &sig).and_then(|()| verify_with(root, &cfg.keyring, &file, &sig));
        if let Err(e) = checked {
            let _ = std::fs::remove_file(&file);
            let _ = std::fs::remove_file(&sig);
            return Err(e);
        }
    }
    Ok(file)
}

/// A package file in a cache directory.
#[derive(Debug, Clone)]
pub struct Cached {
    pub name: String,
    pub version: String,
    pub path: PathBuf,
}

/// Split "name-ver-rel-arch.native.tar.zst" into name and "ver-rel".
pub fn parse_filename(file: &str) -> Option<(String, String)> {
    let stem = file.strip_suffix(".native.tar.zst")?;
    let mut parts = stem.rsplitn(4, '-');
    let _arch = parts.next()?;
    let rel = parts.next()?;
    let ver = parts.next()?;
    let name = parts.next()?;
    Some((name.to_string(), format!("{ver}-{rel}")))
}

/// Every package file in native's cache.
pub fn cache_index(cfg: &Config, root: &Path) -> Vec<Cached> {
    let mut out = vec![];
    for dir in [in_root(root, &cfg.cache_dir)] {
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
        assert_eq!(parse_filename("libgit2-1:1.9.7-3-x86_64.native.tar.zst"), Some(("libgit2".into(), "1:1.9.7-3".into())));
        assert_eq!(parse_filename("sdrpp-brown-git-v1.17.r689.c4535db9-1-x86_64.native.tar.zst"), Some(("sdrpp-brown-git".into(), "v1.17.r689.c4535db9-1".into())));
        assert_eq!(parse_filename("x.native.tar.zst.sig"), None);
        assert_eq!(parse_filename("mesa-1:26.3.1-3-x86_64.native.tar.zst"), Some(("mesa".into(), "1:26.3.1-3".into())));
        assert_eq!(percent_decode("luajit-2.1.1%2Bea9eb7e-1-x86_64.native.tar.zst"), "luajit-2.1.1+ea9eb7e-1-x86_64.native.tar.zst");
        assert_eq!(percent_decode("mesa-1%3A26.3.1-3-x86_64.native.tar.zst"), "mesa-1:26.3.1-3-x86_64.native.tar.zst");
    }
}
