//! Carrying out a plan: checking for file conflicts before anything changes,
//! then removing and installing packages one at a time, each file written
//! under a temporary name and renamed into place. Config files under /etc
//! are never overwritten once you've changed them: the package's default
//! goes to /usr/share/defaults, and your copy stays.

use crate::config::{Config, in_root};
use crate::db::Db;
use crate::hooks::{self, Changes, Op};
use crate::pacman;
use crate::pkgfile::{self, Kind, PkgFile};
use crate::pkginfo::Package;
use crate::resolve::{Plan, Why};
use anyhow::{Context, Result, bail};
use md5::{Digest, Md5};
use std::collections::{BTreeSet, HashMap};
use std::io::Read;
use std::os::unix::fs::{MetadataExt, PermissionsExt};
use std::path::{Path, PathBuf};

pub const DEFAULTS: &str = "usr/share/defaults";

pub struct Options {
    /// Run install scripts and hooks. Off only in tests, where they'd act on
    /// the host instead of the test root.
    pub run_scripts: bool,
    /// What was asked for, recorded with the transaction.
    pub command: String,
}

/// What the transaction wants you to know afterwards.
#[derive(Debug, Default)]
pub struct Outcome {
    /// Config files you changed whose package default changed too.
    pub kept_configs: Vec<String>,
    /// Config files of removed packages that you'd changed, kept as .saved.
    pub saved_configs: Vec<String>,
}

/// Held for the length of a transaction, so two never run at once.
struct Lock(PathBuf);

impl Lock {
    fn take(root: &Path) -> Result<Lock> {
        let path = in_root(root, Path::new("/var/lib/native/lock"));
        std::fs::create_dir_all(path.parent().unwrap())?;
        for _ in 0..2 {
            match std::fs::OpenOptions::new().write(true).create_new(true).open(&path) {
                Ok(mut f) => {
                    use std::io::Write;
                    writeln!(f, "{}", std::process::id())?;
                    return Ok(Lock(path));
                }
                Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {
                    let pid = std::fs::read_to_string(&path).ok().and_then(|s| s.trim().parse::<u32>().ok());
                    match pid {
                        Some(pid) if Path::new(&format!("/proc/{pid}")).exists() => {
                            bail!("another native transaction is running (process {pid})")
                        }
                        // The process that held it is gone: it crashed or was killed.
                        _ => {
                            err!("note: taking over the lock of a native that's no longer running");
                            std::fs::remove_file(&path)?;
                        }
                    }
                }
                Err(e) => return Err(e.into()),
            }
        }
        bail!("couldn't take {}", path.display())
    }
}

/// pacman's own lock, held too while its database is kept, so pacman and
/// native never change the system at the same time.
struct PacmanLock(PathBuf);

impl PacmanLock {
    fn take(root: &Path) -> Result<PacmanLock> {
        let path = in_root(root, Path::new("/var/lib/pacman/db.lck"));
        std::fs::create_dir_all(path.parent().unwrap())?;
        for _ in 0..2 {
            match std::fs::OpenOptions::new().write(true).create_new(true).open(&path) {
                Ok(_) => return Ok(PacmanLock(path)),
                Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {
                    if pacman_running() {
                        bail!("pacman is running; wait for it to finish");
                    }
                    err!("note: removing a stale pacman lock (no pacman is running)");
                    std::fs::remove_file(&path)?;
                }
                Err(e) => return Err(e.into()),
            }
        }
        bail!("couldn't take {}", path.display())
    }
}

impl Drop for PacmanLock {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}

fn pacman_running() -> bool {
    let Ok(rd) = std::fs::read_dir("/proc") else { return false };
    rd.flatten().any(|e| std::fs::read_to_string(e.path().join("comm")).is_ok_and(|c| c.trim() == "pacman"))
}

extern "C" fn hold_signal(_: libc::c_int) {}

/// While held, Ctrl-C, a closed terminal and SIGTERM don't stop the commit
/// half way. A handler rather than SIG_IGN, so hooks and scripts run normally.
struct SignalGuard;

const GUARDED: [libc::c_int; 5] = [libc::SIGINT, libc::SIGTERM, libc::SIGHUP, libc::SIGQUIT, libc::SIGPIPE];

impl SignalGuard {
    fn new() -> SignalGuard {
        for s in GUARDED {
            // SAFETY: installing a handler that does nothing.
            unsafe { libc::signal(s, hold_signal as *const () as libc::sighandler_t) };
        }
        SignalGuard
    }
}

impl Drop for SignalGuard {
    fn drop(&mut self) {
        for s in GUARDED {
            // SAFETY: restoring the default disposition.
            unsafe { libc::signal(s, libc::SIG_DFL) };
        }
    }
}

/// Free bytes on the filesystem holding `path`.
fn free_space(path: &Path) -> Option<u64> {
    use std::os::unix::ffi::OsStrExt;
    let c = std::ffi::CString::new(path.as_os_str().as_bytes()).ok()?;
    let mut st: libc::statvfs = unsafe { std::mem::zeroed() };
    // SAFETY: c is a valid path and st a valid out-pointer.
    if unsafe { libc::statvfs(c.as_ptr(), &mut st) } != 0 {
        return None;
    }
    Some(st.f_bavail as u64 * st.f_frsize as u64)
}

impl Drop for Lock {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}

fn running_as_root() -> bool {
    std::fs::metadata("/proc/self").is_ok_and(|m| m.uid() == 0)
}

pub fn md5_file(path: &Path) -> Result<String> {
    let mut f = std::fs::File::open(path)?;
    let mut h = Md5::new();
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

/// Reject archive paths that would land outside the root.
fn safe(path: &str) -> Result<()> {
    if path.starts_with('/') || Path::new(path).components().any(|c| matches!(c, std::path::Component::ParentDir)) {
        bail!("unsafe path in package: {path}");
    }
    Ok(())
}

/// Carry out `plan`. `files` maps each package to install to its downloaded file.
pub fn commit(cfg: &Config, root: &Path, db: &mut Db, plan: &Plan, files: &HashMap<String, PathBuf>, opts: &Options) -> Result<Outcome> {
    let _lock = Lock::take(root)?;
    let _pacman_lock = if cfg.pacman_compat { Some(PacmanLock::take(root)?) } else { None };
    let mut outcome = Outcome::default();
    let run_scripts = opts.run_scripts && (root == Path::new("/") || running_as_root());

    // Read every package first: a broken file stops us before any change.
    let mut pkgs: Vec<(usize, PkgFile)> = vec![];
    for (i, inst) in plan.install.iter().enumerate() {
        let path = files.get(&inst.sp.pkg.name).with_context(|| format!("no file for {}", inst.sp.pkg.name))?;
        let pf = PkgFile::read(path)?;
        if pf.info.name != inst.sp.pkg.name || pf.info.version != inst.sp.pkg.version {
            bail!("{} is {} {}, not the {} {} the repo lists", path.display(), pf.info.name, pf.info.version, inst.sp.pkg.name, inst.sp.pkg.version);
        }
        for e in &pf.entries {
            safe(&e.path)?;
        }
        pkgs.push((i, pf));
    }

    let leaving: BTreeSet<&str> = plan.remove.iter().map(|r| r.name.as_str()).collect();
    let upgrading: BTreeSet<&str> = plan.install.iter().map(|i| i.sp.pkg.name.as_str()).collect();
    // After an interrupted transaction its packages may have files on disk
    // that no record owns yet; those may be written again.
    let recovering: BTreeSet<String> = match db.interrupted()? {
        Some(t) => {
            err!("note: transaction {} ({}) was interrupted; finishing what it left", t.id, t.command);
            t.planned.into_iter().collect()
        }
        None => BTreeSet::new(),
    };
    check_conflicts(root, db, &pkgs, &leaving, &upgrading, &cfg.skip, &recovering)?;
    if !recovering.is_empty() {
        remove_leftovers(root, &pkgs);
    }

    // Room for the new packages (less what the versions they replace take),
    // plus the defaults copies of config files and some headroom.
    let mut need: i64 = 64 << 20;
    for (_, pf) in &pkgs {
        need += pf.info.size;
        if let Some(old) = db.package(&pf.info.name)? {
            need -= old.size;
        }
    }
    if let Some(free) = free_space(root)
        && need > 0
        && (free as i64) < need
    {
        bail!("not enough space: {} MiB needed, {} MiB free; nothing was changed", need >> 20, free >> 20);
    }

    let changes = changes(db, plan, &pkgs)?;
    let mut hook_list = if run_scripts { hooks::load(root, &cfg.hook_dirs)? } else { vec![] };
    // That hook mirrors pacman's transactions; native records its own.
    hook_list.retain(|h| h.name != "native-sync.hook");
    hooks::run(&hook_list, true, &changes, root)?;
    let planned: Vec<String> = plan.remove.iter().map(|r| r.name.clone()).chain(plan.install.iter().map(|i| i.sp.pkg.name.clone())).collect();
    let _signals = SignalGuard::new();
    db.begin_tx(&opts.command, &planned)?;
    if cfg.pacman_compat {
        pacman::log(root, "NATIVE", &format!("Running 'native {}'", opts.command));
    }

    let pacman_db = in_root(root, Path::new("/var/lib/pacman/local"));
    for r in removal_order(db, plan)? {
        let Some(old) = db.package(&r.name)? else { continue };
        out!("removing {} {}", old.name, old.version);
        // Read now: pacman's copy of it goes with its database entry.
        let script = db_install_script(root, &old.name, &old.version);
        if run_scripts {
            scriptlet(root, &old.name, script.as_deref(), "pre_remove", &[&old.version])?;
        }
        remove_files(root, db, &old, &BTreeSet::new(), &mut outcome)?;
        db.record_remove(&old.name, &old.version, old.explicit)?;
        if cfg.pacman_compat {
            pacman::log(root, "ALPM", &format!("removed {} ({})", old.name, old.version));
        }
        if cfg.pacman_compat {
            pacman::remove_local(&pacman_db, &old.name)?;
        }
        if run_scripts {
            scriptlet(root, &old.name, script.as_deref(), "post_remove", &[&old.version])?;
        }
        let _ = std::fs::remove_dir_all(script_dir(root, &old.name));
    }

    for (i, pf) in &pkgs {
        let inst = &plan.install[*i];
        let old = db.package(&inst.sp.pkg.name)?;
        let new_ver = pf.info.version.as_str();
        let verb = match (&old, &inst.why) {
            (Some(o), _) if matches!(inst.why, Why::Rebuild) || o.version == new_ver => "reinstalling",
            (Some(o), _) if crate::version::vercmp(new_ver, &o.version).is_lt() => "downgrading",
            (Some(_), _) => "upgrading",
            (None, _) => "installing",
        };
        out!("{verb} {} {new_ver}", pf.info.name);
        let script = pf.install.as_deref();
        if run_scripts {
            match &old {
                Some(o) => scriptlet(root, &pf.info.name, script, "pre_upgrade", &[new_ver, &o.version])?,
                None => scriptlet(root, &pf.info.name, script, "pre_install", &[new_ver])?,
            }
        }
        let mut info = extract(cfg, root, pf, files.get(&pf.info.name).unwrap(), old.as_ref(), &mut outcome)?;
        if let Some(o) = &old {
            let keep: BTreeSet<String> = info.files.iter().cloned().collect();
            remove_files(root, db, o, &keep, &mut outcome)?;
        }
        info.explicit = inst.explicit;
        info.repo = inst.sp.repo.clone();
        info.install_date = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs() as i64).unwrap_or(0);
        let action = match verb {
            "reinstalling" => "reinstalled",
            "downgrading" => "downgraded",
            "upgrading" => "upgraded",
            _ => "installed",
        };
        db.record_install(&info, action, old.as_ref().map(|o| o.version.as_str()))?;
        if cfg.pacman_compat {
            let vers = match &old {
                Some(o) if action != "reinstalled" => format!("{} -> {}", o.version, info.version),
                _ => info.version.clone(),
            };
            pacman::log(root, "ALPM", &format!("{action} {} ({vers})", info.name));
        }
        if cfg.pacman_compat {
            pacman::write_local(&pacman_db, &info)?;
            let pdir = pacman_db.join(format!("{}-{}", info.name, info.version));
            if let Some(m) = &pf.mtree {
                std::fs::write(pdir.join("mtree"), m)?;
            }
            if let Some(s) = script {
                std::fs::write(pdir.join("install"), s)?;
            }
        }
        // Keep the install script for this package's eventual removal.
        let sdir = script_dir(root, &pf.info.name);
        let _ = std::fs::remove_dir_all(&sdir);
        if let Some(s) = script {
            std::fs::create_dir_all(&sdir)?;
            std::fs::write(sdir.join("install"), s)?;
        }
        if run_scripts {
            match &old {
                Some(o) => scriptlet(root, &pf.info.name, script, "post_upgrade", &[new_ver, &o.version])?,
                None => scriptlet(root, &pf.info.name, script, "post_install", &[new_ver])?,
            }
        }
    }

    db.finish_tx()?;
    if cfg.pacman_compat {
        pacman::log(root, "ALPM", "transaction completed");
    }
    hooks::run(&hook_list, false, &changes, root)?;
    Ok(outcome)
}

/// Removals with what depends on a package before the package itself.
fn removal_order<'a>(db: &Db, plan: &'a Plan) -> Result<Vec<&'a crate::resolve::Remove>> {
    let mut left: Vec<(&crate::resolve::Remove, Option<Package>)> = vec![];
    for r in &plan.remove {
        left.push((r, db.package(&r.name)?));
    }
    let mut out = vec![];
    while !left.is_empty() {
        let needed = |i: usize| {
            let Some(p) = &left[i].1 else { return false };
            left.iter().enumerate().any(|(j, (_, o))| {
                j != i && o.as_ref().is_some_and(|o| o.depends.iter().any(|d| crate::pkginfo::parse_dep(d).satisfied_by(p)))
            })
        };
        // A dependency cycle: take the first one anyway.
        let i = (0..left.len()).find(|&i| !needed(i)).unwrap_or(0);
        out.push(left.remove(i).0);
    }
    Ok(out)
}

/// Put the packaged versions of installed packages' config files under
/// /usr/share/defaults, for packages installed before native was (pacman
/// left none there). `items` pairs each package with its package file.
pub fn add_defaults(cfg: &Config, root: &Path, db: &mut Db, items: &[(Package, PathBuf)]) -> Result<usize> {
    let _lock = Lock::take(root)?;
    let _pacman_lock = if cfg.pacman_compat { Some(PacmanLock::take(root)?) } else { None };
    let pacman_db = in_root(root, Path::new("/var/lib/pacman/local"));
    let as_root = running_as_root();
    let mut count = 0;
    for (p, file) in items {
        if p.files.is_empty() {
            bail!("{}: record without its file list; not writing it back", p.name);
        }
        let backups: BTreeSet<&str> = p.backup.iter().map(|(f, _)| f.as_str()).collect();
        let mut added: Vec<String> = vec![];
        let mut archive = pkgfile::archive(file)?;
        for e in archive.entries()? {
            let mut e = e?;
            let name = e.path()?.to_string_lossy().to_string();
            if !backups.contains(name.as_str()) || !matches!(e.header().entry_type(), tar::EntryType::Regular | tar::EntryType::Continuous) {
                continue;
            }
            safe(&name)?;
            let h = e.header().clone();
            let def_rel = format!("{DEFAULTS}/{name}");
            write_file(&root.join(&def_rel), &mut e, h.mode()? & 0o7777, as_root.then(|| (h.uid().unwrap_or(0), h.gid().unwrap_or(0))), h.mtime().ok())?;
            added.push(def_rel);
        }
        if added.is_empty() {
            continue;
        }
        for f in added.clone() {
            let mut dir = Path::new(&f).parent();
            while let Some(d) = dir.filter(|d| d.as_os_str().len() > DEFAULTS.len()) {
                added.push(format!("{}/", d.display()));
                dir = d.parent();
            }
        }
        let mut info = p.clone();
        info.files.extend(added);
        info.files.sort();
        info.files.dedup();
        db.update_record(&info)?;
        if cfg.pacman_compat {
            let pdir = pacman_db.join(format!("{}-{}", info.name, info.version));
            // Keep pacman's mtree and install script, which write_local would drop.
            let keep: Vec<(String, Vec<u8>)> = ["mtree", "install"].iter().filter_map(|n| std::fs::read(pdir.join(n)).ok().map(|b| (n.to_string(), b))).collect();
            pacman::write_local(&pacman_db, &info)?;
            for (n, b) in keep {
                std::fs::write(pdir.join(n), b)?;
            }
        }
        count += 1;
    }
    Ok(count)
}

fn script_dir(root: &Path, name: &str) -> PathBuf {
    in_root(root, Path::new("/var/lib/native/scripts")).join(name)
}

/// The install script kept for an installed package: native's copy, or
/// pacman's for packages pacman installed.
fn db_install_script(root: &Path, name: &str, version: &str) -> Option<String> {
    std::fs::read_to_string(script_dir(root, name).join("install"))
        .or_else(|_| std::fs::read_to_string(in_root(root, Path::new("/var/lib/pacman/local")).join(format!("{name}-{version}")).join("install")))
        .ok()
}

/// Run one function of an install script, if the script defines it.
fn scriptlet(root: &Path, name: &str, script: Option<&str>, func: &str, args: &[&str]) -> Result<()> {
    let Some(script) = script else { return Ok(()) };
    if !script.contains(func) {
        return Ok(());
    }
    let rel = format!("tmp/native-{}-{name}.install", std::process::id());
    let host = root.join(&rel);
    std::fs::create_dir_all(host.parent().unwrap())?;
    std::fs::write(&host, script)?;
    let mut argv: Vec<String> = vec![
        "/usr/bin/bash".into(),
        "-c".into(),
        r#". "$1"; shift; f=$1; shift; if declare -F "$f" >/dev/null; then "$f" "$@"; fi"#.into(),
        "native".into(),
        format!("/{rel}"),
        func.into(),
    ];
    argv.extend(args.iter().map(|a| a.to_string()));
    let status = if root == Path::new("/") {
        std::process::Command::new(&argv[0]).args(&argv[1..]).current_dir("/").status()
    } else {
        hooks::chrooted(root, &argv).status()
    };
    let _ = std::fs::remove_file(&host);
    match status {
        Ok(s) if s.success() => Ok(()),
        _ => {
            // Like pacman: a failing scriptlet is reported, not fatal.
            err!("   {name}: {func} failed");
            Ok(())
        }
    }
}

/// Stop before any change if a new file would overwrite one that belongs to
/// another package, or an unowned file already on disk.
fn check_conflicts(root: &Path, db: &Db, pkgs: &[(usize, PkgFile)], leaving: &BTreeSet<&str>, upgrading: &BTreeSet<&str>, skip: &[String], recovering: &BTreeSet<String>) -> Result<()> {
    let owners = db.file_owners()?;
    let mut claimed: HashMap<&str, &str> = HashMap::new();
    let mut problems = vec![];
    for (_, pf) in pkgs {
        let name = pf.info.name.as_str();
        // Owned only by this package or ones being upgraded or removed with it.
        let ours = |path: &str| owners.get(path).is_some_and(|list| list.iter().all(|o| o == name || leaving.contains(o.as_str()) || upgrading.contains(o.as_str())));
        for e in &pf.entries {
            if e.kind == Kind::Dir {
                let rel = e.path.trim_end_matches('/');
                let dest = root.join(rel);
                if dest.symlink_metadata().is_ok_and(|m| !m.is_dir()) && !dest.is_dir() && !ours(rel) {
                    problems.push(format!("{name}: /{} is a file, but the package has a directory there", e.path));
                }
                continue;
            }
            // A directory becoming a file: everything in it has to be going away with the old version.
            let dest = root.join(&e.path);
            if dest.symlink_metadata().is_ok_and(|m| m.is_dir()) {
                let mut stray = None;
                if ours(&format!("{}/", e.path)) {
                    let mut stack = vec![dest.clone()];
                    while let Some(d) = stack.pop() {
                        for c in std::fs::read_dir(&d).into_iter().flatten().flatten() {
                            let rel = c.path().strip_prefix(root).map(|r| r.to_string_lossy().to_string()).unwrap_or_default();
                            let is_dir = c.file_type().is_ok_and(|t| t.is_dir());
                            let key = if is_dir { format!("{rel}/") } else { rel.clone() };
                            if !ours(&key) {
                                stray = Some(rel);
                                break;
                            }
                            if is_dir {
                                stack.push(c.path());
                            }
                        }
                    }
                } else {
                    stray = Some(e.path.clone());
                }
                if let Some(s) = stray {
                    problems.push(format!("{name}: /{} is a directory that has to become a file, but /{s} in it isn't the package's", e.path));
                }
                continue;
            }
            if hooks::patterns_match(skip, &e.path) {
                continue;
            }
            if let Some(other) = claimed.insert(&e.path, name)
                && other != name
            {
                problems.push(format!("{name} and {other} both have /{}", e.path));
            }
            match owners.get(&e.path) {
                Some(list) => {
                    // Fine if every owner is this package, one leaving, or one being
                    // upgraded (a file moving between two packages in one go).
                    if let Some(owner) = list.iter().find(|o| o.as_str() != name && !leaving.contains(o.as_str()) && !upgrading.contains(o.as_str())) {
                        problems.push(format!("{name}: /{} belongs to {owner}", e.path));
                    }
                }
                None => {
                    if root.join(&e.path).symlink_metadata().is_ok() && !is_backup(pf, &e.path) && !recovering.contains(name) {
                        problems.push(format!("{name}: /{} exists and isn't owned by any package", e.path));
                    }
                }
            }
        }
    }
    if !problems.is_empty() {
        problems.sort();
        problems.dedup();
        let more = if problems.len() > 20 { format!("\n  ... and {} more", problems.len() - 20) } else { String::new() };
        problems.truncate(20);
        bail!("file conflicts, nothing was changed:\n  {}{more}", problems.join("\n  "));
    }
    Ok(())
}

fn is_backup(pf: &PkgFile, path: &str) -> bool {
    pf.info.backup.iter().any(|(b, _)| b == path)
}

/// What the transaction will change, for the hooks.
fn changes(db: &Db, plan: &Plan, pkgs: &[(usize, PkgFile)]) -> Result<Changes> {
    let mut c = Changes::default();
    for r in &plan.remove {
        c.packages.push((Op::Remove, r.name.clone()));
        if let Some(old) = db.package(&r.name)? {
            c.paths.extend(old.files.into_iter().map(|f| (Op::Remove, f)));
        }
    }
    for (_, pf) in pkgs {
        let old = db.package(&pf.info.name)?;
        let old_files: BTreeSet<String> = old.as_ref().map(|o| o.files.iter().cloned().collect()).unwrap_or_default();
        c.packages.push((if old.is_some() { Op::Upgrade } else { Op::Install }, pf.info.name.clone()));
        let new_files: BTreeSet<&String> = pf.info.files.iter().collect();
        for f in &pf.info.files {
            c.paths.push((if old_files.contains(f) { Op::Upgrade } else { Op::Install }, f.clone()));
        }
        for f in old_files.iter().filter(|f| !new_files.contains(f)) {
            c.paths.push((Op::Remove, f.clone()));
        }
    }
    Ok(c)
}

/// Write a package's files into the root. Returns its metadata with the file
/// list (including the defaults it placed) and config file hashes.
fn extract(cfg: &Config, root: &Path, pf: &PkgFile, file: &Path, old: Option<&Package>, outcome: &mut Outcome) -> Result<Package> {
    let as_root = running_as_root();
    let backups: BTreeSet<&str> = pf.info.backup.iter().map(|(p, _)| p.as_str()).collect();
    let mut info = pf.info.clone();
    let mut extra_files: Vec<String> = vec![];
    let mut new_backup: Vec<(String, String)> = vec![];
    let mut archive = pkgfile::archive(file)?;
    for e in archive.entries()? {
        let mut e = e?;
        let name = e.path()?.to_string_lossy().to_string();
        if name.starts_with('.') && !name.contains('/') {
            continue;
        }
        safe(&name)?;
        let h = e.header().clone();
        let mode = h.mode()? & 0o7777;
        let rel = name.trim_end_matches('/');
        if h.entry_type() != tar::EntryType::Directory && hooks::patterns_match(&cfg.skip, rel) {
            continue;
        }
        match h.entry_type() {
            tar::EntryType::Directory => {
                let dest = root.join(rel);
                // The old version had a file here (checked: it was the package's).
                if dest.symlink_metadata().is_ok() && !dest.is_dir() {
                    std::fs::remove_file(&dest).with_context(|| format!("replacing /{rel} with a directory"))?;
                }
                if !dest.is_dir() {
                    std::fs::create_dir_all(&dest).with_context(|| format!("creating /{rel}"))?;
                    std::fs::set_permissions(&dest, std::fs::Permissions::from_mode(mode))?;
                    if as_root {
                        std::os::unix::fs::lchown(&dest, Some(h.uid()? as u32), Some(h.gid()? as u32))?;
                    }
                }
            }
            tar::EntryType::Regular | tar::EntryType::Continuous => {
                if backups.contains(rel) {
                    // The default goes under /usr/share/defaults; /etc is decided below.
                    let def_rel = format!("{DEFAULTS}/{rel}");
                    let def = root.join(&def_rel);
                    write_file(&def, &mut e, mode, as_root.then(|| (h.uid().unwrap_or(0), h.gid().unwrap_or(0))), h.mtime().ok())?;
                    extra_files.push(def_rel);
                    let hash = md5_file(&def)?;
                    place_config(root, rel, &def, &hash, old, outcome)?;
                    new_backup.push((rel.to_string(), hash));
                } else if hooks::patterns_match(&cfg.keep, rel) && root.join(rel).symlink_metadata().is_ok() {
                    // Yours to keep: the package's version only goes to the defaults.
                    let def_rel = format!("{DEFAULTS}/{rel}");
                    write_file(&root.join(&def_rel), &mut e, mode, None, h.mtime().ok())?;
                    extra_files.push(def_rel);
                    if md5_file(&root.join(rel)).ok() != md5_file(&root.join(format!("{DEFAULTS}/{rel}"))).ok() {
                        outcome.kept_configs.push(format!("/{rel}"));
                    }
                } else {
                    write_file(&root.join(rel), &mut e, mode, as_root.then(|| (h.uid().unwrap_or(0), h.gid().unwrap_or(0))), h.mtime().ok())?;
                }
            }
            tar::EntryType::Symlink => {
                let target = e.link_name()?.context("symlink without target")?.to_path_buf();
                let dest = root.join(rel);
                let tmp = tmp_name(&dest);
                let _ = std::fs::remove_file(&tmp);
                std::os::unix::fs::symlink(&target, &tmp)?;
                if as_root {
                    std::os::unix::fs::lchown(&tmp, Some(h.uid()? as u32), Some(h.gid()? as u32))?;
                }
                set_link_mtime(&tmp, h.mtime().unwrap_or(0));
                clear_dir_for_file(&dest)?;
                std::fs::rename(&tmp, &dest).with_context(|| format!("placing /{rel}"))?;
            }
            tar::EntryType::Link => {
                let target = e.link_name()?.context("hard link without target")?.to_string_lossy().to_string();
                safe(&target)?;
                let dest = root.join(rel);
                let tmp = tmp_name(&dest);
                let _ = std::fs::remove_file(&tmp);
                std::fs::hard_link(root.join(&target), &tmp)?;
                clear_dir_for_file(&dest)?;
                std::fs::rename(&tmp, &dest).with_context(|| format!("placing /{rel}"))?;
            }
            t => bail!("{}: unsupported entry {t:?} for /{rel}", pf.info.name),
        }
    }
    for f in extra_files.clone() {
        let mut dir = Path::new(&f).parent();
        while let Some(d) = dir.filter(|d| d.as_os_str().len() > DEFAULTS.len()) {
            extra_files.push(format!("{}/", d.display()));
            dir = d.parent();
        }
    }
    extra_files.sort();
    extra_files.dedup();
    info.files.extend(extra_files);
    info.backup = new_backup;
    Ok(info)
}

fn set_link_mtime(path: &Path, mtime: u64) {
    use std::os::unix::ffi::OsStrExt;
    let Ok(c) = std::ffi::CString::new(path.as_os_str().as_bytes()) else { return };
    let t = libc::timespec { tv_sec: mtime as libc::time_t, tv_nsec: 0 };
    // SAFETY: c is a valid NUL-terminated path and times points at two timespecs.
    unsafe { libc::utimensat(libc::AT_FDCWD, c.as_ptr(), [t, t].as_ptr(), libc::AT_SYMLINK_NOFOLLOW) };
}

/// Temporary files an interrupted transaction left in these packages' directories.
fn remove_leftovers(root: &Path, pkgs: &[(usize, PkgFile)]) {
    let mut dirs: BTreeSet<PathBuf> = BTreeSet::new();
    for (_, pf) in pkgs {
        for e in &pf.entries {
            if e.kind == Kind::Dir {
                dirs.insert(root.join(e.path.trim_end_matches('/')));
            }
        }
    }
    for d in dirs {
        let Ok(rd) = std::fs::read_dir(&d) else { continue };
        for e in rd.flatten() {
            let name = e.file_name().to_string_lossy().to_string();
            let Some(rest) = name.strip_prefix(".native-") else { continue };
            let pid = rest.split('-').next().and_then(|p| p.parse::<u32>().ok());
            if pid.is_some_and(|p| p != std::process::id() && !Path::new(&format!("/proc/{p}")).exists()) {
                let _ = std::fs::remove_file(e.path());
            }
        }
    }
}

/// The old version had a directory where the new one has a file (checked:
/// everything in it was the package's).
fn clear_dir_for_file(dest: &Path) -> Result<()> {
    if dest.symlink_metadata().is_ok_and(|m| m.is_dir()) {
        std::fs::remove_dir_all(dest).with_context(|| format!("replacing {} with a file", dest.display()))?;
    }
    Ok(())
}

fn tmp_name(dest: &Path) -> PathBuf {
    let name = dest.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default();
    dest.with_file_name(format!(".native-{}-{name}", std::process::id()))
}

fn write_file(dest: &Path, data: &mut impl Read, mode: u32, owner: Option<(u64, u64)>, mtime: Option<u64>) -> Result<()> {
    if let Some(dir) = dest.parent() {
        std::fs::create_dir_all(dir)?;
    }
    let tmp = tmp_name(dest);
    {
        let mut out = std::fs::File::create(&tmp).with_context(|| format!("writing {}", tmp.display()))?;
        std::io::copy(data, &mut out)?;
        if let Some(t) = mtime {
            out.set_modified(std::time::UNIX_EPOCH + std::time::Duration::from_secs(t))?;
        }
        out.sync_data()?;
    }
    if let Some((uid, gid)) = owner {
        std::os::unix::fs::lchown(&tmp, Some(uid as u32), Some(gid as u32))?;
    }
    // After chown, which clears setuid bits.
    std::fs::set_permissions(&tmp, std::fs::Permissions::from_mode(mode))?;
    clear_dir_for_file(dest)?;
    std::fs::rename(&tmp, dest).with_context(|| format!("placing {}", dest.display()))?;
    Ok(())
}

/// Put a config file's default in place under /etc unless you've changed yours.
fn place_config(root: &Path, rel: &str, default: &Path, new_hash: &str, old: Option<&Package>, outcome: &mut Outcome) -> Result<()> {
    let dest = root.join(rel);
    let copy = || -> Result<()> {
        let mut src = std::fs::File::open(default)?;
        let meta = default.metadata()?;
        let owner = running_as_root().then(|| (meta.uid() as u64, meta.gid() as u64));
        let mtime = meta.modified().ok().and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok()).map(|d| d.as_secs());
        write_file(&dest, &mut src, meta.permissions().mode() & 0o7777, owner, mtime)
    };
    if dest.symlink_metadata().is_err() {
        return copy();
    }
    let current = md5_file(&dest).unwrap_or_default();
    if current == new_hash {
        return Ok(());
    }
    let old_default = old.and_then(|o| o.backup.iter().find(|(p, _)| p == rel)).map(|(_, h)| h.as_str());
    if old_default == Some(current.as_str()) {
        // You never changed it: take the new default.
        return copy();
    }
    // Yours stays. Worth a mention only if the package's default moved on.
    if old_default != Some(new_hash) {
        outcome.kept_configs.push(format!("/{rel}"));
    }
    Ok(())
}

/// Remove a package's files that aren't in `keep` (the new version's files)
/// and aren't owned by another package. Changed config files are kept as
/// .saved. Emptied directories go too.
fn remove_files(root: &Path, db: &Db, p: &Package, keep: &BTreeSet<String>, outcome: &mut Outcome) -> Result<()> {
    let backups: HashMap<&str, &str> = p.backup.iter().map(|(f, h)| (f.as_str(), h.as_str())).collect();
    let mut dirs = vec![];
    for f in &p.files {
        if keep.contains(f) {
            continue;
        }
        if db.owners(f)?.iter().any(|o| o != &p.name) {
            continue;
        }
        if f.ends_with('/') {
            dirs.push(f.clone());
            continue;
        }
        let path = root.join(f);
        if let Some(hash) = backups.get(f.as_str()) {
            if keep.contains(f) {
                continue;
            }
            if path.exists() && md5_file(&path).ok().as_deref() != Some(*hash) {
                let saved = PathBuf::from(format!("{}.saved", path.display()));
                std::fs::rename(&path, &saved)?;
                outcome.saved_configs.push(format!("/{f}.saved"));
                continue;
            }
        }
        // The new version made this a directory.
        if path.symlink_metadata().is_ok_and(|m| m.is_dir()) {
            continue;
        }
        match std::fs::remove_file(&path) {
            Ok(()) => {}
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            // A directory above it became a file: it's gone already.
            Err(e) if e.raw_os_error() == Some(libc::ENOTDIR) => {}
            Err(e) => return Err(e).with_context(|| format!("removing /{f}")),
        }
    }
    // Deepest first; only empty directories, never through a symlink.
    dirs.sort_by_key(|d| std::cmp::Reverse(d.matches('/').count()));
    for d in dirs {
        let path = root.join(d.trim_end_matches('/'));
        if path.symlink_metadata().is_ok_and(|m| m.is_dir()) {
            let _ = std::fs::remove_dir(&path);
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::pkgfile::tests::make_pkg;
    use crate::resolve;
    use crate::syncdb::SyncPkg;

    struct Env {
        dir: PathBuf,
        root: PathBuf,
        cfg: Config,
        db: Db,
    }

    fn env(name: &str) -> Env {
        let dir = std::env::temp_dir().join(format!("native-tx-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let root = dir.join("root");
        std::fs::create_dir_all(&root).unwrap();
        let db = Db::open_rw(&root.join("var/lib/native/native.db")).unwrap();
        Env { dir, root, cfg: Config { verify: false, ..Default::default() }, db }
    }

    fn sp(path: &Path) -> SyncPkg {
        let pf = PkgFile::read(path).unwrap();
        SyncPkg { repo: "forge".into(), filename: path.file_name().unwrap().to_string_lossy().into(), csize: 0, sha256: String::new(), pkg: pf.info }
    }

    fn apply(e: &mut Env, plan: &Plan, pkgs: &[&Path]) -> Outcome {
        let files: HashMap<String, PathBuf> = pkgs.iter().map(|p| (PkgFile::read(p).unwrap().info.name, p.to_path_buf())).collect();
        commit(&e.cfg, &e.root, &mut e.db, plan, &files, &Options { run_scripts: false, command: "test".into() }).unwrap()
    }

    #[test]
    fn install_upgrade_remove_with_configs() {
        let mut e = env("cycle");
        let v1 = make_pkg(
            &e.dir,
            "pkgname = hello\npkgver = 1.0-1\nbackup = etc/hello.conf\nbackup = etc/other.conf\n",
            None,
            &[("etc/", None), ("etc/hello.conf", Some(b"greeting=hi\n")), ("etc/other.conf", Some(b"a=1\n")), ("usr/", None), ("usr/bin/", None), ("usr/bin/hello", Some(b"v1")), ("usr/share/", None), ("usr/share/hello/", None), ("usr/share/hello/old.txt", Some(b"old"))],
        );
        let plan = resolve::install(&[], &[sp(&v1)], &["hello".into()]).unwrap();
        apply(&mut e, &plan, &[&v1]);
        assert_eq!(std::fs::read(e.root.join("usr/bin/hello")).unwrap(), b"v1");
        assert_eq!(std::fs::read(e.root.join("etc/hello.conf")).unwrap(), b"greeting=hi\n");
        assert_eq!(std::fs::read(e.root.join("usr/share/defaults/etc/hello.conf")).unwrap(), b"greeting=hi\n");
        assert!(e.root.join("var/lib/pacman/local/hello-1.0-1/desc").exists());
        let rec = e.db.package("hello").unwrap().unwrap();
        assert!(rec.explicit);
        assert!(rec.files.contains(&"usr/share/defaults/etc/hello.conf".to_string()));

        // You edit one config; both defaults change in the next version.
        std::fs::write(e.root.join("etc/hello.conf"), b"greeting=yo\n").unwrap();
        let v2 = make_pkg(
            &e.dir,
            "pkgname = hello\npkgver = 2.0-1\nbackup = etc/hello.conf\nbackup = etc/other.conf\n",
            None,
            &[("etc/", None), ("etc/hello.conf", Some(b"greeting=hello\n")), ("etc/other.conf", Some(b"a=2\n")), ("usr/", None), ("usr/bin/", None), ("usr/bin/hello", Some(b"v2"))],
        );
        let installed = e.db.packages().unwrap();
        let plan = resolve::update(&installed, &[sp(&v2)], &[]).unwrap();
        let out = apply(&mut e, &plan, &[&v2]);
        assert_eq!(std::fs::read(e.root.join("usr/bin/hello")).unwrap(), b"v2");
        assert_eq!(std::fs::read(e.root.join("etc/hello.conf")).unwrap(), b"greeting=yo\n", "your change is kept");
        assert_eq!(std::fs::read(e.root.join("usr/share/defaults/etc/hello.conf")).unwrap(), b"greeting=hello\n");
        assert_eq!(std::fs::read(e.root.join("etc/other.conf")).unwrap(), b"a=2\n", "unchanged config follows the package");
        assert_eq!(out.kept_configs, ["/etc/hello.conf"]);
        assert!(!e.root.join("usr/share/hello").exists(), "files dropped by the new version are gone");
        assert!(!e.root.join("var/lib/pacman/local/hello-1.0-1").exists());
        assert!(e.root.join("var/lib/pacman/local/hello-2.0-1").exists());

        let installed = e.db.packages().unwrap();
        let plan = resolve::remove(&installed, &["hello".into()], false, false, &[]).unwrap();
        let out = apply(&mut e, &plan, &[]);
        assert!(!e.root.join("usr/bin/hello").exists());
        assert!(!e.root.join("etc/other.conf").exists());
        assert_eq!(out.saved_configs, ["/etc/hello.conf.saved"]);
        assert!(e.root.join("etc/hello.conf.saved").exists());
        assert!(!e.root.join("usr/share/defaults/etc/hello.conf").exists());
        assert!(e.db.package("hello").unwrap().is_none());
        let h = e.db.history(Some("hello"), 10).unwrap();
        assert_eq!(h.iter().map(|r| r.action.as_str()).collect::<Vec<_>>(), ["removed", "upgraded", "installed"]);
        let _ = std::fs::remove_dir_all(&e.dir);
    }

    #[test]
    fn skip_and_keep() {
        let mut e = env("skip");
        e.cfg.skip = vec!["usr/share/fonts/noto/*".into(), "!*NotoMono-*".into()];
        e.cfg.keep = vec!["etc/thing".into()];
        let files = |v: &'static [u8]| -> Vec<(&'static str, Option<&'static [u8]>)> {
            vec![("etc/", None), ("etc/thing", Some(v)), ("usr/", None), ("usr/share/", None), ("usr/share/fonts/", None), ("usr/share/fonts/noto/", None), ("usr/share/fonts/noto/NotoSans-A.ttf", Some(b"a")), ("usr/share/fonts/noto/NotoMono-A.ttf", Some(b"m"))]
        };
        let v1 = make_pkg(&e.dir, "pkgname = f\npkgver = 1-1\n", None, &files(b"1"));
        // An unowned file where a skipped one would go is no conflict.
        std::fs::create_dir_all(e.root.join("usr/share/fonts/noto")).unwrap();
        std::fs::write(e.root.join("usr/share/fonts/noto/NotoSans-A.ttf"), b"mine").unwrap();
        let plan = resolve::install(&[], &[sp(&v1)], &["f".into()]).unwrap();
        apply(&mut e, &plan, &[&v1]);
        assert_eq!(std::fs::read(e.root.join("usr/share/fonts/noto/NotoSans-A.ttf")).unwrap(), b"mine");
        assert!(e.root.join("usr/share/fonts/noto/NotoMono-A.ttf").exists());
        assert_eq!(std::fs::read(e.root.join("etc/thing")).unwrap(), b"1", "first install writes it");
        std::fs::write(e.root.join("etc/thing"), b"edited").unwrap();
        let v2 = make_pkg(&e.dir, "pkgname = f\npkgver = 2-1\n", None, &files(b"2"));
        let installed = e.db.packages().unwrap();
        let plan = resolve::update(&installed, &[sp(&v2)], &[]).unwrap();
        let out = apply(&mut e, &plan, &[&v2]);
        assert_eq!(std::fs::read(e.root.join("etc/thing")).unwrap(), b"edited");
        assert_eq!(std::fs::read(e.root.join("usr/share/defaults/etc/thing")).unwrap(), b"2");
        assert_eq!(out.kept_configs, ["/etc/thing"]);
        let _ = std::fs::remove_dir_all(&e.dir);
    }

    #[test]
    fn conflicts_stop_before_any_change() {
        let mut e = env("conflict");
        let a = make_pkg(&e.dir, "pkgname = a\npkgver = 1-1\n", None, &[("usr/", None), ("usr/bin/", None), ("usr/bin/tool", Some(b"a"))]);
        let plan = resolve::install(&[], &[sp(&a)], &["a".into()]).unwrap();
        apply(&mut e, &plan, &[&a]);
        let b = make_pkg(&e.dir, "pkgname = b\npkgver = 1-1\n", None, &[("usr/", None), ("usr/bin/", None), ("usr/bin/b", Some(b"b")), ("usr/bin/tool", Some(b"b"))]);
        std::fs::write(e.root.join("usr/bin/stray"), b"x").unwrap();
        let c = make_pkg(&e.dir, "pkgname = c\npkgver = 1-1\n", None, &[("usr/", None), ("usr/bin/", None), ("usr/bin/stray", Some(b"c"))]);
        let installed = e.db.packages().unwrap();
        for (p, msg) in [(&b, "belongs to a"), (&c, "isn't owned by any package")] {
            let plan = resolve::install(&installed, &[sp(p)], &[sp(p).pkg.name]).unwrap();
            let files: HashMap<String, PathBuf> = [(sp(p).pkg.name, p.to_path_buf())].into();
            let err = commit(&e.cfg, &e.root, &mut e.db, &plan, &files, &Options { run_scripts: false, command: "test".into() }).unwrap_err().to_string();
            assert!(err.contains(msg), "{err}");
        }
        assert!(!e.root.join("usr/bin/b").exists(), "nothing of b was written");
        assert_eq!(std::fs::read(e.root.join("usr/bin/tool")).unwrap(), b"a");
        assert!(!e.root.join("var/lib/native/lock").exists(), "lock released after a failure");
        let _ = std::fs::remove_dir_all(&e.dir);
    }

    #[test]
    fn interrupted_transaction_is_finished_by_the_next() {
        let mut e = env("crash");
        let p = make_pkg(&e.dir, "pkgname = p\npkgver = 1-1\n", None, &[("usr/", None), ("usr/bin/", None), ("usr/bin/p", Some(b"p")), ("usr/bin/q", Some(b"q"))]);
        // A transaction for p started, wrote one file, and the power went.
        e.db.begin_tx("install p", &["p".into()]).unwrap();
        std::fs::create_dir_all(e.root.join("usr/bin")).unwrap();
        std::fs::write(e.root.join("usr/bin/p"), b"half").unwrap();
        let mut fresh = Db::open_rw(&e.root.join("var/lib/native/native.db")).unwrap();
        assert!(fresh.interrupted().unwrap().is_some());
        let plan = resolve::install(&[], &[sp(&p)], &["p".into()]).unwrap();
        let files: HashMap<String, PathBuf> = [("p".to_string(), p.clone())].into();
        commit(&e.cfg, &e.root, &mut fresh, &plan, &files, &Options { run_scripts: false, command: "install p".into() }).unwrap();
        assert_eq!(std::fs::read(e.root.join("usr/bin/p")).unwrap(), b"p");
        assert!(fresh.interrupted().unwrap().is_none());
        let t = fresh.last_tx().unwrap().unwrap();
        assert_eq!((t.status.as_str(), t.changes.len()), ("done", 1));
        // A stray file with no interrupted transaction behind it is still a conflict.
        std::fs::write(e.root.join("usr/bin/stray"), b"x").unwrap();
        let s = make_pkg(&e.dir, "pkgname = s\npkgver = 1-1\n", None, &[("usr/", None), ("usr/bin/", None), ("usr/bin/stray", Some(b"s"))]);
        let plan = resolve::install(&fresh.packages().unwrap(), &[sp(&s)], &["s".into()]).unwrap();
        let files: HashMap<String, PathBuf> = [("s".to_string(), s.clone())].into();
        assert!(commit(&e.cfg, &e.root, &mut fresh, &plan, &files, &Options { run_scripts: false, command: "install s".into() }).is_err());
        let _ = std::fs::remove_dir_all(&e.dir);
    }

    #[test]
    fn file_moves_to_a_new_package_installed_first() {
        // The scx case: tools moves out of scheds into a package that's new.
        let mut e = env("move-new");
        let a1 = make_pkg(&e.dir, "pkgname = scheds\npkgver = 1-1\n", None, &[("usr/", None), ("usr/bin/", None), ("usr/bin/tui", Some(b"1")), ("usr/bin/sched", Some(b"1"))]);
        let plan = resolve::install(&[], &[sp(&a1)], &["scheds".into()]).unwrap();
        apply(&mut e, &plan, &[&a1]);
        let a2 = make_pkg(&e.dir, "pkgname = scheds\npkgver = 2-1\ndepend = tools\n", None, &[("usr/", None), ("usr/bin/", None), ("usr/bin/sched", Some(b"2"))]);
        let b = make_pkg(&e.dir, "pkgname = tools\npkgver = 2-1\n", None, &[("usr/", None), ("usr/bin/", None), ("usr/bin/tui", Some(b"2"))]);
        let installed = e.db.packages().unwrap();
        let plan = resolve::update(&installed, &[sp(&a2), sp(&b)], &[]).unwrap();
        assert_eq!(plan.install.iter().map(|i| i.sp.pkg.name.as_str()).collect::<Vec<_>>(), ["tools", "scheds"], "tools goes first");
        apply(&mut e, &plan, &[&a2, &b]);
        assert_eq!(std::fs::read(e.root.join("usr/bin/tui")).unwrap(), b"2", "scheds' upgrade must not delete the tools copy");
        assert_eq!(e.db.owners("usr/bin/tui").unwrap(), ["tools"]);
        let _ = std::fs::remove_dir_all(&e.dir);
    }

    #[test]
    fn a_path_changes_between_file_and_directory() {
        let mut e = env("retype");
        let v1 = make_pkg(&e.dir, "pkgname = t\npkgver = 1-1\n", None, &[("usr/", None), ("usr/lib/", None), ("usr/lib/plugin", Some(b"file")), ("usr/lib/data/", None), ("usr/lib/data/a", Some(b"a"))]);
        let plan = resolve::install(&[], &[sp(&v1)], &["t".into()]).unwrap();
        apply(&mut e, &plan, &[&v1]);
        // plugin becomes a directory, data becomes a file.
        let v2 = make_pkg(&e.dir, "pkgname = t\npkgver = 2-1\n", None, &[("usr/", None), ("usr/lib/", None), ("usr/lib/plugin/", None), ("usr/lib/plugin/x.so", Some(b"x")), ("usr/lib/data", Some(b"now a file"))]);
        let installed = e.db.packages().unwrap();
        let plan = resolve::update(&installed, &[sp(&v2)], &[]).unwrap();
        apply(&mut e, &plan, &[&v2]);
        assert_eq!(std::fs::read(e.root.join("usr/lib/plugin/x.so")).unwrap(), b"x");
        assert_eq!(std::fs::read(e.root.join("usr/lib/data")).unwrap(), b"now a file");
        // A directory with something of yours in it isn't swept away.
        let v3 = make_pkg(&e.dir, "pkgname = t\npkgver = 3-1\n", None, &[("usr/", None), ("usr/lib/", None), ("usr/lib/plugin", Some(b"file again")), ("usr/lib/data", Some(b"f"))]);
        std::fs::write(e.root.join("usr/lib/plugin/mine"), b"mine").unwrap();
        let installed = e.db.packages().unwrap();
        let plan = resolve::update(&installed, &[sp(&v3)], &[]).unwrap();
        let files: HashMap<String, PathBuf> = [("t".to_string(), v3.clone())].into();
        let err = commit(&e.cfg, &e.root, &mut e.db, &plan, &files, &Options { run_scripts: false, command: "t".into() }).unwrap_err().to_string();
        assert!(err.contains("usr/lib/plugin"), "{err}");
        assert_eq!(std::fs::read(e.root.join("usr/lib/plugin/mine")).unwrap(), b"mine");
        let _ = std::fs::remove_dir_all(&e.dir);
    }

    #[test]
    fn files_move_between_upgraded_packages() {
        let mut e = env("move");
        let a1 = make_pkg(&e.dir, "pkgname = a\npkgver = 1-1\n", None, &[("usr/", None), ("usr/lib/", None), ("usr/lib/x.so", Some(b"1"))]);
        let b1 = make_pkg(&e.dir, "pkgname = b\npkgver = 1-1\n", None, &[("usr/", None), ("usr/lib/", None), ("usr/lib/b.so", Some(b"1"))]);
        let plan = resolve::install(&[], &[sp(&a1), sp(&b1)], &["a".into(), "b".into()]).unwrap();
        apply(&mut e, &plan, &[&a1, &b1]);
        // x.so moves from a to b.
        let a2 = make_pkg(&e.dir, "pkgname = a\npkgver = 2-1\n", None, &[("usr/", None), ("usr/lib/", None), ("usr/lib/a.so", Some(b"2"))]);
        let b2 = make_pkg(&e.dir, "pkgname = b\npkgver = 2-1\n", None, &[("usr/", None), ("usr/lib/", None), ("usr/lib/b.so", Some(b"2")), ("usr/lib/x.so", Some(b"2"))]);
        let installed = e.db.packages().unwrap();
        let plan = resolve::update(&installed, &[sp(&a2), sp(&b2)], &[]).unwrap();
        apply(&mut e, &plan, &[&a2, &b2]);
        assert_eq!(std::fs::read(e.root.join("usr/lib/x.so")).unwrap(), b"2", "b's copy stays even though a dropped it");
        assert_eq!(e.db.owners("usr/lib/x.so").unwrap(), ["b"]);
        let _ = std::fs::remove_dir_all(&e.dir);
    }
}
