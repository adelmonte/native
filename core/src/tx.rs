//! Carrying out a plan: checking for file conflicts before anything changes,
//! then removing and installing packages one at a time, each file written
//! under a temporary name and renamed into place. Config files under /etc
//! are never overwritten once you've changed them: the package's default
//! goes to /usr/share/defaults, and your copy stays.

use crate::config::{Config, in_root};
use crate::db::Db;
use crate::hooks::{self, Changes, Op};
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

#[derive(Debug, Default)]
pub struct Options {
    /// Run install scripts and hooks. Off only in tests, where they'd act on
    /// the host instead of the test root.
    pub run_scripts: bool,
    /// What was asked for, recorded with the transaction.
    pub command: String,
    /// Skip install scripts; hooks still run (--noscriptlet).
    pub no_scriptlets: bool,
    /// Change the database only: no files written or removed, no scripts (--dbonly).
    pub db_only: bool,
    /// Paths (globs) that may be written over though they exist or another
    /// package owns them; that package stops owning them (--overwrite).
    pub overwrite: Vec<String>,
    /// An app root's: files the same as another app's are stored once,
    /// hard linked through this directory (see apps::share).
    pub store: Option<PathBuf>,
}

/// What the transaction wants you to know afterwards.
#[derive(Debug, Default)]
pub struct Outcome {
    /// Config files you changed whose package default changed too.
    pub kept_configs: Vec<String>,
    /// Config files you changed that took their package's changes too.
    pub merged_configs: Vec<String>,
    /// Config files of removed packages that you'd changed, kept as .saved.
    pub saved_configs: Vec<String>,
}

thread_local! {
    static HELD: std::cell::RefCell<Vec<PathBuf>> = const { std::cell::RefCell::new(vec![]) };
}

/// native's lock, held from before planning to the end of a commit, so
/// nothing changes the system under a plan. Taking it again where it's
/// already held does nothing.
pub struct Lock {
    root: Option<PathBuf>,
    file: Option<std::fs::File>,
}

impl Lock {
    pub fn take(_cfg: &Config, root: &Path) -> Result<Lock> {
        Lock::take_root(root)
    }

    pub fn take_root(root: &Path) -> Result<Lock> {
        if HELD.with(|h| h.borrow().iter().any(|r| r == root)) {
            return Ok(Lock { root: None, file: None });
        }
        use std::io::{Seek, Write};
        use std::os::fd::AsRawFd;
        let path = in_root(root, Path::new("/var/lib/native/lock"));
        std::fs::create_dir_all(path.parent().unwrap())?;
        let mut f = std::fs::OpenOptions::new().read(true).write(true).create(true).truncate(false).open(&path).with_context(|| format!("opening {}", path.display()))?;
        // SAFETY: flock on an open descriptor.
        if unsafe { libc::flock(f.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } != 0 {
            let pid = std::fs::read_to_string(&path).unwrap_or_default();
            bail!("another native is running (process {})", pid.trim());
        }
        // The kernel drops the lock when the process dies, however it dies.
        f.set_len(0)?;
        f.rewind()?;
        writeln!(f, "{}", std::process::id())?;
        HELD.with(|h| h.borrow_mut().push(root.to_path_buf()));
        Ok(Lock { root: Some(root.to_path_buf()), file: Some(f) })
    }
}

impl Drop for Lock {
    fn drop(&mut self) {
        if let Some(f) = &self.file {
            use std::os::fd::AsRawFd;
            // Closing alone leaves it held while a child another thread is
            // starting still has its copy.
            // SAFETY: flock on an open descriptor.
            unsafe { libc::flock(f.as_raw_fd(), libc::LOCK_UN) };
        }
        if let Some(r) = &self.root {
            HELD.with(|h| h.borrow_mut().retain(|x| x != r));
        }
    }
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
    let _lock = Lock::take(cfg, root)?;
    let mut outcome = Outcome::default();
    let run_scripts = opts.run_scripts && (root == Path::new("/") || running_as_root());
    let scriptlets = run_scripts && !opts.no_scriptlets && !opts.db_only;

    // Read every package first: a broken file stops us before any change.
    let mut pkgs: Vec<(usize, PkgFile)> = vec![];
    for (i, inst) in plan.install.iter().enumerate() {
        let path = files.get(&inst.sp.pkg.name).with_context(|| format!("no file for {}", inst.sp.pkg.name))?;
        let mut pf = PkgFile::read(path)?;
        // Recorded as planned: with this system's stand-ins.
        cfg.adapt(&mut pf.info);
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
    let takeovers = if opts.db_only { vec![] } else { check_conflicts(root, db, &pkgs, files, &leaving, &upgrading, &cfg.skip, &recovering, &opts.overwrite)? };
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
    // That hook records transactions made outside native; native records its own.
    hook_list.retain(|h| h.name != "native-sync.hook");
    hooks::run(&hook_list, true, &changes, root)?;
    let planned: Vec<String> = plan.remove.iter().map(|r| r.name.clone()).chain(plan.install.iter().map(|i| i.sp.pkg.name.clone())).collect();
    let _signals = SignalGuard::new();
    db.begin_tx(&opts.command, &planned)?;
    for (owner, path) in &takeovers {
        crate::log::write("NATIVE", &format!("warning: /{path} overwritten; {owner} no longer owns it"));
        db.disown(owner, path)?;
    }

    // Files the incoming packages have stay on disk when the package that had
    // them is removed (a package replaced by another): no gap without them,
    // and your edits to shared config files carry over.
    let mut incoming: BTreeSet<String> = BTreeSet::new();
    for (_, pf) in &pkgs {
        incoming.extend(pf.info.files.iter().filter(|f| f.ends_with('/') || !hooks::patterns_match(&cfg.skip, f)).cloned());
        incoming.extend(pf.info.backup.iter().map(|(b, _)| format!("{DEFAULTS}/{b}")));
    }
    let mut removed_backups: HashMap<String, String> = HashMap::new();
    let steps = plan.remove.len() + pkgs.len();
    let mut step = 0;
    out!("");
    crate::ui::section(
        if pkgs.is_empty() {
            "Removing"
        } else if plan.remove.is_empty() {
            "Installing"
        } else {
            "Applying"
        },
        "",
    );
    for r in removal_order(db, plan)? {
        let Some(old) = db.package(&r.name)? else { continue };
        step += 1;
        crate::ui::step(step, steps, "removing", &old.name, &old.version);
        // Read now: the script goes with the package's database entry.
        let script = db_install_script(root, &old.name, &old.version);
        if scriptlets {
            scriptlet(root, &old.name, script.as_deref(), "pre_remove", &[&old.version])?;
        }
        if !opts.db_only {
            remove_files(cfg, root, db, &old, &incoming, plan.purge, &mut outcome)?;
        }
        removed_backups.extend(old.backup.iter().cloned());
        db.record_remove(&old.name, &old.version, old.explicit)?;
        crate::log::write("NATIVE", &format!("removed {} ({})", old.name, old.version));
        if scriptlets {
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
        step += 1;
        crate::ui::step(step, steps, verb, &pf.info.name, new_ver);
        let script = pf.install.as_deref();
        if scriptlets {
            match &old {
                Some(o) => scriptlet(root, &pf.info.name, script, "pre_upgrade", &[new_ver, &o.version])?,
                None => scriptlet(root, &pf.info.name, script, "pre_install", &[new_ver])?,
            }
        }
        let mut info = if opts.db_only {
            pf.info.clone()
        } else {
            extract(cfg, root, pf, files.get(&pf.info.name).unwrap(), old.as_ref(), &removed_backups, opts.store.as_deref(), &mut outcome)?
        };
        if let Some(o) = old.as_ref().filter(|_| !opts.db_only) {
            let keep: BTreeSet<String> = info.files.iter().cloned().collect();
            remove_files(cfg, root, db, o, &keep, false, &mut outcome)?;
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
        crate::log::write(
            "NATIVE",
            &match &old {
                Some(o) if o.version != info.version => format!("{action} {} ({} -> {})", info.name, o.version, info.version),
                _ => format!("{action} {} ({})", info.name, info.version),
            },
        );
        // Keep the install script for this package's eventual removal.
        let sdir = script_dir(root, &pf.info.name);
        let _ = std::fs::remove_dir_all(&sdir);
        if let Some(s) = script {
            std::fs::create_dir_all(&sdir)?;
            std::fs::write(sdir.join("install"), s)?;
        }
        // Before its script: a later package's script may already run a
        // program that loads libsystemd.
        if cfg.stand_in.contains_key("libsystemd") {
            libsystemd_links(root);
        }
        if scriptlets {
            match &old {
                Some(o) => scriptlet(root, &pf.info.name, script, "post_upgrade", &[new_ver, &o.version])?,
                None => scriptlet(root, &pf.info.name, script, "post_install", &[new_ver])?,
            }
        }
    }

    db.finish_tx()?;
    // Read again: a hook this transaction installed or changed
    // (dkms, an initramfs generator, a cache hook) acts on this transaction.
    let mut hook_list = if run_scripts { hooks::load(root, &cfg.hook_dirs)? } else { vec![] };
    hook_list.retain(|h| h.name != "native-sync.hook");
    hooks::run(&hook_list, false, &changes, root)?;
    Ok(outcome)
}

/// Removals with what depends on a package before the package itself.
/// Where elogind stands in for systemd's library (stand_in's "libsystemd"):
/// programs built for systemd load libsystemd.so.0 and get elogind's, in 32
/// bits too, and builds asking pkg-config for libsystemd get elogind's.
pub fn libsystemd_links(root: &Path) {
    for (dir, theirs, ours) in [
        ("usr/lib", "libelogind.so.0", "libsystemd.so.0"),
        ("usr/lib", "libelogind.so", "libsystemd.so"),
        ("usr/lib32", "libelogind.so.0", "libsystemd.so.0"),
        ("usr/lib32", "libelogind.so", "libsystemd.so"),
        ("usr/lib/pkgconfig", "libelogind.pc", "libsystemd.pc"),
        ("usr/lib32/pkgconfig", "libelogind.pc", "libsystemd.pc"),
    ] {
        let d = in_root(root, Path::new("/").join(dir).as_path());
        if d.join(theirs).exists() && d.join(ours).symlink_metadata().is_err() {
            let _ = std::os::unix::fs::symlink(theirs, d.join(ours));
        }
    }
}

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

fn script_dir(root: &Path, name: &str) -> PathBuf {
    in_root(root, Path::new("/var/lib/native/scripts")).join(name)
}

/// The install script kept for an installed package.
fn db_install_script(root: &Path, name: &str, _version: &str) -> Option<String> {
    std::fs::read_to_string(script_dir(root, name).join("install")).ok()
}

/// Run one function of an install script, if the script defines it.
fn scriptlet(root: &Path, name: &str, script: Option<&str>, func: &str, args: &[&str]) -> Result<()> {
    let Some(script) = script else { return Ok(()) };
    if !script.contains(func) {
        return Ok(());
    }
    // Not /tmp: a predictable name there lets any local user plant a symlink
    // or swap the script before root runs it. A root-only directory, a new file.
    let dir_rel = "var/lib/native/run";
    let dir = root.join(dir_rel);
    std::fs::create_dir_all(&dir)?;
    if dir.symlink_metadata()?.file_type().is_symlink() {
        bail!("{} is a symlink; not running install scripts through it", dir.display());
    }
    std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700))?;
    let rel = format!("{dir_rel}/{}-{name}.install", std::process::id());
    let host = root.join(&rel);
    let _ = std::fs::remove_file(&host);
    {
        use std::os::unix::fs::OpenOptionsExt;
        let mut f = std::fs::OpenOptions::new().write(true).create_new(true).mode(0o600).open(&host)?;
        std::io::Write::write_all(&mut f, script.as_bytes())?;
    }
    let mut argv: Vec<String> = vec![
        "/usr/bin/bash".into(),
        "-c".into(),
        // The script is sourced with no positional parameters: some
        // scripts end in `op=$1; shift; $op "$@"` (sgml-common, docbook-sgml),
        // which would otherwise run the script's own path.
        format!(r#"{}__native_s=$1; __native_f=$2; shift 2; __native_a=("$@"); set --; . "$__native_s"; if declare -F "$__native_f" >/dev/null; then "$__native_f" "${{__native_a[@]}}"; fi"#, hooks::SYSTEMD_SHIMS),
        "native".into(),
        format!("/{rel}"),
        func.into(),
    ];
    argv.extend(args.iter().map(|a| a.to_string()));
    let cmd = if root == Path::new("/") {
        let mut c = std::process::Command::new(&argv[0]);
        c.args(&argv[1..]).current_dir("/");
        c
    } else {
        hooks::chrooted(root, &argv)
    };
    let status = crate::ui::run_indented(cmd, 9, None);
    let _ = std::fs::remove_file(&host);
    match status {
        Ok(true) => Ok(()),
        _ => {
            // A failing scriptlet is reported, not fatal.
            crate::ui::warn(format!("{name}: {func} failed"));
            Ok(())
        }
    }
}

/// Whether the regular file `path` in package file `pkg` is byte for byte the
/// one already at that path.
fn same_on_disk(pkg: &Path, root: &Path, path: &str) -> bool {
    let Ok(disk) = std::fs::read(root.join(path)) else { return false };
    let Ok(mut ar) = pkgfile::archive(pkg) else { return false };
    let Ok(entries) = ar.entries() else { return false };
    let layout = pkgfile::Layout;
    for mut e in entries.flatten() {
        if e.path().is_ok_and(|p| layout.path(&p.to_string_lossy()).is_some_and(|f| f == path)) {
            let mut data = vec![];
            return e.header().entry_type().is_file() && e.read_to_end(&mut data).is_ok() && data == disk;
        }
    }
    false
}

/// Stop before any change if a new file would overwrite one that belongs to
/// another package, or an unowned file already on disk (unless it's already
/// exactly the package's).
#[allow(clippy::too_many_arguments)]
/// Returns the (owner, path) pairs --overwrite lets a new package take.
fn check_conflicts(
    root: &Path,
    db: &Db,
    pkgs: &[(usize, PkgFile)],
    files: &HashMap<String, PathBuf>,
    leaving: &BTreeSet<&str>,
    upgrading: &BTreeSet<&str>,
    skip: &[String],
    recovering: &BTreeSet<String>,
    overwrite: &[String],
) -> Result<Vec<(String, String)>> {
    let mut takeovers = vec![];
    let owners = db.file_owners()?;
    let mut claimed: HashMap<&str, &str> = HashMap::new();
    // Directories the new packages have (or need, above their files), and
    // their other entries: one's file must not land on another's directory.
    let mut dir_claims: HashMap<String, BTreeSet<&str>> = HashMap::new();
    let mut nondirs: Vec<(&str, &str, bool)> = vec![];
    let mut problems = vec![];
    let mut unowned: Vec<(&str, &str)> = vec![];
    for (_, pf) in pkgs {
        let name = pf.info.name.as_str();
        for e in &pf.entries {
            let rel = e.path.trim_end_matches('/');
            if e.kind == Kind::Dir {
                dir_claims.entry(rel.to_string()).or_default().insert(name);
            } else if !hooks::patterns_match(skip, rel) {
                nondirs.push((rel, name, matches!(e.kind, Kind::Symlink(_))));
            } else {
                continue;
            }
            let mut up = Path::new(rel).parent();
            while let Some(d) = up.filter(|d| !d.as_os_str().is_empty()) {
                dir_claims.entry(d.to_string_lossy().to_string()).or_default().insert(name);
                up = d.parent();
            }
        }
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
                    for owner in list.iter().filter(|o| o.as_str() != name && !leaving.contains(o.as_str()) && !upgrading.contains(o.as_str())) {
                        if hooks::patterns_match(overwrite, &e.path) {
                            takeovers.push((owner.clone(), e.path.clone()));
                        } else {
                            problems.push(format!("{name}: /{} belongs to {owner}  (--overwrite '/{}' takes it)", e.path, e.path));
                        }
                    }
                }
                None => {
                    if root.join(&e.path).symlink_metadata().is_ok() && !is_backup(pf, &e.path) && !recovering.contains(name) && !hooks::patterns_match(overwrite, &e.path) {
                        unowned.push((name, e.path.as_str()));
                    }
                }
            }
        }
    }
    for (name, path) in unowned {
        if !files.get(name).is_some_and(|f| same_on_disk(f, root, path)) {
            problems.push(format!("{name}: /{path} exists and isn't owned by any package"));
        }
    }
    for (path, name, symlink) in nondirs {
        let Some(others) = dir_claims.get(path) else { continue };
        let Some(other) = others.iter().find(|o| **o != name) else { continue };
        // A symlink to a directory already in place (usr/lib64 -> lib) stays one.
        if symlink && root.join(path).symlink_metadata().is_ok_and(|m| m.file_type().is_symlink()) {
            continue;
        }
        problems.push(format!("{name} has a file at /{path}, where {other} has a directory"));
    }
    if !problems.is_empty() {
        problems.sort();
        problems.dedup();
        let more = if problems.len() > 20 { format!("\n  ... and {} more", problems.len() - 20) } else { String::new() };
        problems.truncate(20);
        bail!("file conflicts, nothing was changed:\n  {}{more}", problems.join("\n  "));
    }
    Ok(takeovers)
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
/// list (including the defaults it placed, less what `skip` left out) and
/// config file hashes. `removed_backups` has the config file hashes of
/// packages removed in this transaction, for one replacing another.
#[allow(clippy::too_many_arguments)]
fn extract(cfg: &Config, root: &Path, pf: &PkgFile, file: &Path, old: Option<&Package>, removed_backups: &HashMap<String, String>, store: Option<&Path>, outcome: &mut Outcome) -> Result<Package> {
    let as_root = running_as_root();
    let backups: BTreeSet<&str> = pf.info.backup.iter().map(|(p, _)| p.as_str()).collect();
    let mut info = pf.info.clone();
    let mut extra_files: Vec<String> = vec![];
    let mut new_backup: Vec<(String, String)> = vec![];
    // Where each regular file's packaged content went, for hard links to it.
    let mut written: HashMap<String, PathBuf> = HashMap::new();
    let mut skipped: BTreeSet<String> = BTreeSet::new();
    // A new package in another root (a new system, a sandbox): its files go to
    // the disk together at the end, not one by one, which is slow on many disks.
    let together = if root != Path::new("/") && old.is_none() { Some(root.metadata()?.dev()) } else { None };
    let mut unsynced = false;
    let mut archive = pkgfile::archive(file)?;
    let layout = pkgfile::Layout;
    for e in archive.entries()? {
        let mut e = e?;
        let Some(name) = layout.path(&e.path()?.to_string_lossy()) else { continue };
        safe(&name)?;
        let h = e.header().clone();
        let mode = h.mode()? & 0o7777;
        let owner = as_root.then(|| (h.uid().unwrap_or(0), h.gid().unwrap_or(0)));
        let rel = name.trim_end_matches('/');
        if h.entry_type() != tar::EntryType::Directory && hooks::patterns_match(&cfg.skip, rel) {
            skipped.insert(rel.to_string());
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
            tar::EntryType::Regular | tar::EntryType::Continuous | tar::EntryType::Link => {
                let def_rel = format!("{DEFAULTS}/{rel}");
                let def = root.join(&def_rel);
                let is_config = backups.contains(rel);
                let is_kept = hooks::patterns_match(&cfg.keep, rel);
                // Config and keep files: the package's version goes to the
                // defaults, and the live copy is decided from there.
                let target = if is_config || is_kept { def.clone() } else { root.join(rel) };
                // The default as it was, for merging its changes into your copy.
                let old_default = if is_config && cfg.merge_configs { std::fs::read(&def).ok() } else { None };
                if h.entry_type() == tar::EntryType::Link {
                    let to = layout.target(&e.link_name()?.context("hard link without target")?.to_string_lossy());
                    safe(&to)?;
                    let Some(src) = written.get(to.trim_end_matches('/')).cloned() else {
                        // Its target was skipped: so is the link.
                        skipped.insert(rel.to_string());
                        continue;
                    };
                    if let Some(dir) = target.parent() {
                        std::fs::create_dir_all(dir)?;
                    }
                    let tmp = tmp_name(&target);
                    let _ = std::fs::remove_file(&tmp);
                    std::fs::hard_link(&src, &tmp).with_context(|| format!("linking /{rel}"))?;
                    clear_dir_for_file(&target)?;
                    std::fs::rename(&tmp, &target).with_context(|| format!("placing /{rel}"))?;
                } else {
                    // xattrs in security.*/trusted.* need root; a test run without it skips them.
                    let xattrs = if as_root { entry_xattrs(&mut e)? } else { vec![] };
                    let later = together.is_some()
                        && target.symlink_metadata().is_err()
                        && target.parent().and_then(|d| d.metadata().ok()).map(|m| m.dev()) == together;
                    write_file(&target, &mut e, mode, owner, h.mtime().ok(), &xattrs, !later)?;
                    unsynced |= later;
                    // Configs stay the app's own.
                    if let Some(st) = store.filter(|_| !is_config && !is_kept && !rel.starts_with("etc/")) {
                        crate::apps::share(st, &target).with_context(|| format!("storing /{rel}"))?;
                    }
                }
                written.insert(rel.to_string(), target.clone());
                if is_config {
                    extra_files.push(def_rel);
                    let hash = md5_file(&def)?;
                    place_config(root, rel, &def, &hash, old, removed_backups, old_default.as_deref(), outcome)?;
                    new_backup.push((rel.to_string(), hash));
                } else if is_kept {
                    extra_files.push(def_rel);
                    if root.join(rel).symlink_metadata().is_ok() {
                        // Yours to keep: the package's version only goes to the defaults.
                        if md5_file(&root.join(rel)).ok() != md5_file(&def).ok() {
                            outcome.kept_configs.push(format!("/{rel}"));
                        }
                    } else {
                        copy_file(&def, &root.join(rel))?;
                    }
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
            t => bail!("{}: unsupported entry {t:?} for /{rel}", pf.info.name),
        }
    }
    if unsynced {
        sync_filesystem(root)?;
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
    // What skip left out isn't the package's: removing it later must not
    // take a file of yours that sits there.
    info.files.retain(|f| !skipped.contains(f.as_str()));
    info.files.extend(extra_files);
    info.files.sort();
    info.files.dedup();
    info.backup = new_backup;
    Ok(info)
}

/// Copy a file with its mode, owner and time, through a temporary name.
fn copy_file(src: &Path, dest: &Path) -> Result<()> {
    let mut f = std::fs::File::open(src)?;
    let meta = src.metadata()?;
    let owner = running_as_root().then(|| (meta.uid() as u64, meta.gid() as u64));
    let mtime = meta.modified().ok().and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok()).map(|d| d.as_secs());
    write_file(dest, &mut f, meta.permissions().mode() & 0o7777, owner, mtime, &[], true)
}

/// Wait until everything written to `dir`'s filesystem is on the disk.
fn sync_filesystem(dir: &Path) -> Result<()> {
    use std::os::fd::AsRawFd;
    let d = std::fs::File::open(dir)?;
    // SAFETY: d is an open file for the whole call.
    if unsafe { libc::syncfs(d.as_raw_fd()) } != 0 {
        return Err(std::io::Error::last_os_error()).with_context(|| format!("writing {} to the disk", dir.display()));
    }
    Ok(())
}

fn set_link_mtime(path: &Path, mtime: u64) {
    use std::os::unix::ffi::OsStrExt;
    let Ok(c) = std::ffi::CString::new(path.as_os_str().as_bytes()) else { return };
    let t = libc::timespec { tv_sec: mtime as libc::time_t, tv_nsec: 0 };
    // SAFETY: c is a valid NUL-terminated path and times points at two timespecs.
    unsafe { libc::utimensat(libc::AT_FDCWD, c.as_ptr(), [t, t].as_ptr(), libc::AT_SYMLINK_NOFOLLOW) };
}

/// Extended attributes an archive entry carries (pax SCHILY.xattr.*), such
/// as file capabilities (security.capability on newuidmap, mtr-packet...).
fn entry_xattrs<R: Read>(e: &mut tar::Entry<R>) -> Result<Vec<(String, Vec<u8>)>> {
    let mut out = vec![];
    if let Some(exts) = e.pax_extensions()? {
        for ext in exts {
            let ext = ext?;
            if let Some(name) = ext.key().ok().and_then(|k| k.strip_prefix("SCHILY.xattr.")) {
                out.push((name.to_string(), ext.value_bytes().to_vec()));
            }
        }
    }
    Ok(out)
}

fn set_xattr(path: &Path, name: &str, value: &[u8]) -> Result<()> {
    use std::os::unix::ffi::OsStrExt;
    let p = std::ffi::CString::new(path.as_os_str().as_bytes())?;
    let n = std::ffi::CString::new(name)?;
    // SAFETY: p and n are valid NUL-terminated strings; value is a valid slice.
    let r = unsafe { libc::lsetxattr(p.as_ptr(), n.as_ptr(), value.as_ptr().cast(), value.len(), 0) };
    if r != 0 {
        return Err(std::io::Error::last_os_error().into());
    }
    Ok(())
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

fn write_file(dest: &Path, data: &mut impl Read, mode: u32, owner: Option<(u64, u64)>, mtime: Option<u64>, xattrs: &[(String, Vec<u8>)], sync: bool) -> Result<()> {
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
        if sync {
            out.sync_data()?;
        }
    }
    if let Some((uid, gid)) = owner {
        std::os::unix::fs::lchown(&tmp, Some(uid as u32), Some(gid as u32))?;
    }
    // After chown, which clears setuid bits.
    std::fs::set_permissions(&tmp, std::fs::Permissions::from_mode(mode))?;
    // After chown too, which clears file capabilities.
    for (name, value) in xattrs {
        set_xattr(&tmp, name, value).with_context(|| format!("setting {name} on {}", dest.display()))?;
    }
    clear_dir_for_file(dest)?;
    std::fs::rename(&tmp, dest).with_context(|| format!("placing {}", dest.display()))?;
    Ok(())
}

/// Put a config file's default in place under /etc unless you've changed yours.
fn place_config(root: &Path, rel: &str, default: &Path, new_hash: &str, old: Option<&Package>, removed_backups: &HashMap<String, String>, old_content: Option<&[u8]>, outcome: &mut Outcome) -> Result<()> {
    let dest = root.join(rel);
    if dest.symlink_metadata().is_err() {
        return copy_file(default, &dest);
    }
    let current = md5_file(&dest).unwrap_or_default();
    if current == new_hash {
        return Ok(());
    }
    let old_default = old
        .and_then(|o| o.backup.iter().find(|(p, _)| p == rel))
        .map(|(_, h)| h.as_str())
        .or_else(|| removed_backups.get(rel).map(String::as_str));
    if old_default == Some(current.as_str()) {
        // You never changed it: take the new default.
        return copy_file(default, &dest);
    }
    if old_default == Some(new_hash) {
        return Ok(());
    }
    // Both changed: the package's changes go into yours when they don't collide.
    if let Some(merged) = old_content.filter(|c| old_default == Some(md5_hex(c).as_str())).and_then(|c| merge3(&dest, c, default)) {
        let mut bak = dest.clone().into_os_string();
        bak.push(".bak");
        copy_file(&dest, Path::new(&bak))?;
        std::fs::write(&dest, merged).with_context(|| format!("writing /{rel}"))?;
        outcome.merged_configs.push(format!("/{rel}"));
        return Ok(());
    }
    // Yours stays.
    outcome.kept_configs.push(format!("/{rel}"));
    Ok(())
}

fn md5_hex(data: &[u8]) -> String {
    Md5::digest(data).iter().map(|b| format!("{b:02x}")).collect()
}

/// `mine` with the changes from `old` to `new` put in (diff3); None when they
/// touch the same lines, a file isn't text, or diff3 isn't there.
fn merge3(mine: &Path, old: &[u8], new: &Path) -> Option<Vec<u8>> {
    let base = tmp_name(new);
    std::fs::write(&base, old).ok()?;
    let out = std::process::Command::new("diff3").arg("-m").arg(mine).arg(&base).arg(new).stderr(std::process::Stdio::null()).output();
    let _ = std::fs::remove_file(&base);
    let out = out.ok()?;
    out.status.success().then_some(out.stdout)
}

/// A config file that removing with `purge` deletes.
#[derive(Debug)]
pub struct Purged {
    pub path: String,
    pub package: String,
    /// Differs from what the package installed: without purge it would be kept as .saved.
    pub changed: bool,
}

/// What a config file is compared against to tell whether you changed it;
/// None for a file that isn't a config file.
fn config_reference(cfg: &Config, root: &Path, backups: &HashMap<&str, &str>, f: &str) -> Option<Option<String>> {
    match backups.get(f) {
        Some(hash) => Some(Some(hash.to_string())),
        None if hooks::patterns_match(&cfg.keep, f) => Some(md5_file(&root.join(DEFAULTS).join(f)).ok()),
        None => None,
    }
}

/// Put the config files that a removal since `since` kept as .saved back in
/// place, for packages an undo has just put back. One that has been changed
/// again since stays, and so does its .saved. The files put back.
pub fn restore_saved(cfg: &Config, root: &Path, db: &Db, packages: &[String], since: i64) -> Result<Vec<String>> {
    use std::os::unix::fs::MetadataExt;
    let mut out = vec![];
    for name in packages {
        let Some(p) = db.package(name)? else { continue };
        let backups: HashMap<&str, &str> = p.backup.iter().map(|(f, h)| (f.as_str(), h.as_str())).collect();
        for f in &p.files {
            let Some(Some(default)) = config_reference(cfg, root, &backups, f) else { continue };
            let path = root.join(f);
            if md5_file(&path).ok() != Some(default) {
                continue;
            }
            // Renaming a file sets its ctime: an older removal's .saved isn't this one's.
            let saved = std::iter::once(format!("{}.saved", path.display())).chain((1..).map(|n| format!("{}.saved.{n}", path.display())));
            let newest = saved.map_while(|s| Some((Path::new(&s).symlink_metadata().ok()?.ctime(), s))).last();
            if let Some((_, from)) = newest.filter(|(at, _)| *at >= since) {
                std::fs::rename(&from, &path).with_context(|| format!("putting {from} back"))?;
                out.push(format!("/{f}"));
            }
        }
    }
    Ok(out)
}

/// The config files a purging `plan` deletes, for showing before it's agreed to.
pub fn purged_configs(cfg: &Config, root: &Path, db: &Db, plan: &Plan) -> Result<Vec<Purged>> {
    let mut out = vec![];
    if !plan.purge {
        return Ok(out);
    }
    let going: BTreeSet<&str> = plan.remove.iter().map(|r| r.name.as_str()).collect();
    for r in &plan.remove {
        let Some(p) = db.package(&r.name)? else { continue };
        let backups: HashMap<&str, &str> = p.backup.iter().map(|(f, h)| (f.as_str(), h.as_str())).collect();
        for f in &p.files {
            if f.ends_with('/') || hooks::patterns_match(&cfg.skip, f) || db.owners(f)?.iter().any(|o| !going.contains(o.as_str())) {
                continue;
            }
            let path = root.join(f);
            let Some(reference) = config_reference(cfg, root, &backups, f) else { continue };
            if !path.is_file() {
                continue;
            }
            out.push(Purged { path: format!("/{f}"), package: p.name.clone(), changed: md5_file(&path).ok() != reference });
        }
    }
    Ok(out)
}

/// Remove a package's files that aren't in `keep` (files the new version or
/// an incoming package has) and aren't owned by another package. Config
/// files you changed, and files under `keep_patterns` that differ from the
/// package's version, are kept as .saved. Paths under `skip` are never the
/// package's to remove, even where an older record lists them. Emptied
/// directories go too.
fn remove_files(cfg: &Config, root: &Path, db: &Db, p: &Package, keep: &BTreeSet<String>, purge: bool, outcome: &mut Outcome) -> Result<()> {
    let backups: HashMap<&str, &str> = p.backup.iter().map(|(f, h)| (f.as_str(), h.as_str())).collect();
    let mut dirs = vec![];
    let mut doomed = vec![];
    let mut saved = vec![];
    // Decided before anything goes, while the defaults are still there to compare.
    for f in &p.files {
        if keep.contains(f) || db.owners(f)?.iter().any(|o| o != &p.name) {
            continue;
        }
        if !f.ends_with('/') && hooks::patterns_match(&cfg.skip, f) {
            continue;
        }
        if f.ends_with('/') {
            dirs.push(f.clone());
            continue;
        }
        let path = root.join(f);
        let reference = config_reference(cfg, root, &backups, f);
        if let Some(reference) = reference
            && !purge
            && path.is_file()
            && md5_file(&path).ok() != reference
        {
            saved.push((f.clone(), path));
            continue;
        }
        doomed.push((f.clone(), path));
    }
    for (_, path) in saved {
        let mut to = PathBuf::from(format!("{}.saved", path.display()));
        let mut n = 1;
        while to.symlink_metadata().is_ok() {
            to = PathBuf::from(format!("{}.saved.{n}", path.display()));
            n += 1;
        }
        std::fs::rename(&path, &to)?;
        outcome.saved_configs.push(format!("/{}", to.strip_prefix(root).unwrap_or(&to).display()));
    }
    for (f, path) in doomed {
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
        commit(&e.cfg, &e.root, &mut e.db, plan, &files, &Options { run_scripts: false, command: "test".into(), ..Default::default() }).unwrap()
    }

    #[test]
    fn install_upgrade_remove_with_configs() {
        let mut e = env("cycle");
        let v1 = make_pkg(
            &e.dir,
            "hello", "1.0-1", "backup = [\"etc/hello.conf\", \"etc/other.conf\"]\n", &[],
            &[("etc/", None), ("etc/hello.conf", Some(b"greeting=hi\n")), ("etc/other.conf", Some(b"a=1\n")), ("usr/", None), ("usr/bin/", None), ("usr/bin/hello", Some(b"v1")), ("usr/share/", None), ("usr/share/hello/", None), ("usr/share/hello/old.txt", Some(b"old"))],
        );
        let plan = resolve::install(&[], &[sp(&v1)], &["hello".into()]).unwrap();
        apply(&mut e, &plan, &[&v1]);
        assert_eq!(std::fs::read(e.root.join("usr/bin/hello")).unwrap(), b"v1");
        assert_eq!(std::fs::read(e.root.join("etc/hello.conf")).unwrap(), b"greeting=hi\n");
        assert_eq!(std::fs::read(e.root.join("usr/share/defaults/etc/hello.conf")).unwrap(), b"greeting=hi\n");
        let rec = e.db.package("hello").unwrap().unwrap();
        assert!(rec.explicit);
        assert!(rec.files.contains(&"usr/share/defaults/etc/hello.conf".to_string()));

        // You edit one config; both defaults change in the next version.
        std::fs::write(e.root.join("etc/hello.conf"), b"greeting=yo\n").unwrap();
        let v2 = make_pkg(
            &e.dir,
            "hello", "2.0-1", "backup = [\"etc/hello.conf\", \"etc/other.conf\"]\n", &[],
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
        assert!(out.merged_configs.is_empty(), "the same line changed on both sides: no merge");
        assert!(!e.root.join("usr/share/hello").exists(), "files dropped by the new version are gone");

        let installed = e.db.packages().unwrap();
        let plan = resolve::remove(&installed, &["hello".into()], Default::default(), &[]).unwrap();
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
    fn a_native_package_installs_upgrades_and_goes() {
        let mut e = env("nativefmt");
        let files: &[crate::pkgfile::tests::TestFile] = &[("etc/", None), ("etc/hello.conf", Some(b"a=1\n")), ("usr/", None), ("usr/bin/", None), ("usr/bin/hello", Some(b"v1")), ("usr/bin/hi", Some(b"=>usr/bin/hello"))];
        let v1 = make_pkg(&e.dir, "hello", "1.0-1", "backup = [\"etc/hello.conf\"]\n", &[], files);
        let plan = resolve::install(&[], &[sp(&v1)], &["hello".into()]).unwrap();
        apply(&mut e, &plan, &[&v1]);
        assert_eq!(std::fs::read(e.root.join("usr/bin/hi")).unwrap(), b"v1");
        assert!(!e.root.join("package.toml").exists() && !e.root.join("files").exists());
        assert!(e.db.package("hello").unwrap().unwrap().files.contains(&"usr/bin/hi".to_string()));
        // Upgraded, and again.
        let v2 = make_pkg(&e.dir, "hello", "2.0-1", "", &[], &[("usr/", None), ("usr/bin/", None), ("usr/bin/hello", Some(b"v2"))]);
        let installed = e.db.packages().unwrap();
        let plan = resolve::install(&installed, &[sp(&v2)], &["hello".into()]).unwrap();
        apply(&mut e, &plan, &[&v2]);
        assert!(!e.root.join("usr/bin/hi").exists());
        let v3 = make_pkg(&e.dir, "hello", "3.0-1", "", &[], &[("usr/", None), ("usr/bin/", None), ("usr/bin/hello", Some(b"v3"))]);
        let installed = e.db.packages().unwrap();
        let plan = resolve::install(&installed, &[sp(&v3)], &["hello".into()]).unwrap();
        apply(&mut e, &plan, &[&v3]);
        assert_eq!(std::fs::read(e.root.join("usr/bin/hello")).unwrap(), b"v3");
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
        let v1 = make_pkg(&e.dir, "f", "1-1", "", &[], &files(b"1"));
        // An unowned file where a skipped one would go is no conflict.
        std::fs::create_dir_all(e.root.join("usr/share/fonts/noto")).unwrap();
        std::fs::write(e.root.join("usr/share/fonts/noto/NotoSans-A.ttf"), b"mine").unwrap();
        let plan = resolve::install(&[], &[sp(&v1)], &["f".into()]).unwrap();
        apply(&mut e, &plan, &[&v1]);
        assert_eq!(std::fs::read(e.root.join("usr/share/fonts/noto/NotoSans-A.ttf")).unwrap(), b"mine");
        assert!(e.root.join("usr/share/fonts/noto/NotoMono-A.ttf").exists());
        assert_eq!(std::fs::read(e.root.join("etc/thing")).unwrap(), b"1", "first install writes it");
        std::fs::write(e.root.join("etc/thing"), b"edited").unwrap();
        let v2 = make_pkg(&e.dir, "f", "2-1", "", &[], &files(b"2"));
        let installed = e.db.packages().unwrap();
        let plan = resolve::update(&installed, &[sp(&v2)], &[]).unwrap();
        let out = apply(&mut e, &plan, &[&v2]);
        assert_eq!(std::fs::read(e.root.join("etc/thing")).unwrap(), b"edited");
        assert_eq!(std::fs::read(e.root.join("usr/share/defaults/etc/thing")).unwrap(), b"2");
        assert_eq!(out.kept_configs, ["/etc/thing"]);
        let _ = std::fs::remove_dir_all(&e.dir);
    }

    #[test]
    fn an_unowned_file_identical_to_the_packages_is_taken_over() {
        let mut e = env("same");
        std::fs::create_dir_all(e.root.join("etc/keys")).unwrap();
        std::fs::write(e.root.join("etc/keys/k.gpg"), b"key").unwrap();
        let a = make_pkg(&e.dir, "a", "1-1", "", &[], &[("etc/", None), ("etc/keys/", None), ("etc/keys/k.gpg", Some(b"key"))]);
        let plan = resolve::install(&[], &[sp(&a)], &["a".into()]).unwrap();
        apply(&mut e, &plan, &[&a]);
        assert_eq!(e.db.owners("etc/keys/k.gpg").unwrap(), ["a"]);
        let _ = std::fs::remove_dir_all(&e.dir);
    }

    #[test]
    fn overwrite_takes_owned_and_stray_files() {
        let mut e = env("overwrite");
        let a = make_pkg(&e.dir, "a", "1-1", "", &[], &[("usr/", None), ("usr/bin/", None), ("usr/bin/tool", Some(b"a"))]);
        let plan = resolve::install(&[], &[sp(&a)], &["a".into()]).unwrap();
        apply(&mut e, &plan, &[&a]);
        std::fs::write(e.root.join("usr/bin/stray"), b"x").unwrap();
        let b = make_pkg(&e.dir, "b", "1-1", "", &[], &[("usr/", None), ("usr/bin/", None), ("usr/bin/tool", Some(b"b")), ("usr/bin/stray", Some(b"b"))]);
        let plan = resolve::install(&e.db.packages().unwrap(), &[sp(&b)], &["b".into()]).unwrap();
        let files: HashMap<String, PathBuf> = [("b".to_string(), b.clone())].into();
        commit(&e.cfg, &e.root, &mut e.db, &plan, &files, &Options { overwrite: vec!["usr/bin/*".into()], ..Default::default() }).unwrap();
        assert_eq!(std::fs::read(e.root.join("usr/bin/tool")).unwrap(), b"b");
        assert_eq!(std::fs::read(e.root.join("usr/bin/stray")).unwrap(), b"b");
        assert_eq!(e.db.owners("usr/bin/tool").unwrap(), ["b"], "a no longer owns it");
        let plan = resolve::remove(&e.db.packages().unwrap(), &["a".into()], Default::default(), &[]).unwrap();
        apply(&mut e, &plan, &[]);
        assert!(e.root.join("usr/bin/tool").exists(), "removing a leaves b's file");
        let _ = std::fs::remove_dir_all(&e.dir);
    }

    #[test]
    fn dbonly_records_without_touching_files() {
        let mut e = env("dbonly");
        let a = make_pkg(&e.dir, "a", "1-1", "", &[], &[("usr/", None), ("usr/bin/", None), ("usr/bin/tool", Some(b"a"))]);
        let plan = resolve::install(&[], &[sp(&a)], &["a".into()]).unwrap();
        let files: HashMap<String, PathBuf> = [("a".to_string(), a.clone())].into();
        commit(&e.cfg, &e.root, &mut e.db, &plan, &files, &Options { db_only: true, ..Default::default() }).unwrap();
        assert!(!e.root.join("usr/bin/tool").exists());
        assert_eq!(e.db.packages().unwrap().len(), 1);
        let _ = std::fs::remove_dir_all(&e.dir);
    }

    #[test]
    fn a_changed_config_takes_the_new_defaults_changes() {
        let mut e = env("merge");
        let files = |conf: &'static [u8]| vec![("etc/", None), ("etc/m.conf", Some(conf))];
        let v1 = make_pkg(&e.dir, "m", "1-1", "backup = [\"etc/m.conf\"]\n", &[], &files(b"a=1\nb=1\nc=1\nd=1\ne=1\n"));
        let plan = resolve::install(&[], &[sp(&v1)], &["m".into()]).unwrap();
        apply(&mut e, &plan, &[&v1]);
        std::fs::write(e.root.join("etc/m.conf"), b"a=mine\nb=1\nc=1\nd=1\ne=1\n").unwrap();
        let v2 = make_pkg(&e.dir, "m", "2-1", "backup = [\"etc/m.conf\"]\n", &[], &files(b"a=1\nb=1\nc=1\nd=1\ne=2\n"));
        let plan = resolve::update(&e.db.packages().unwrap(), &[sp(&v2)], &[]).unwrap();
        let out = apply(&mut e, &plan, &[&v2]);
        if std::process::Command::new("diff3").arg("--version").output().is_err() {
            assert_eq!(out.kept_configs, ["/etc/m.conf"]);
            return;
        }
        assert_eq!(out.merged_configs, ["/etc/m.conf"]);
        assert!(out.kept_configs.is_empty());
        assert_eq!(std::fs::read(e.root.join("etc/m.conf")).unwrap(), b"a=mine\nb=1\nc=1\nd=1\ne=2\n");
        assert_eq!(std::fs::read(e.root.join("etc/m.conf.bak")).unwrap(), b"a=mine\nb=1\nc=1\nd=1\ne=1\n");
        let _ = std::fs::remove_dir_all(&e.dir);
    }

    #[test]
    fn conflicts_stop_before_any_change() {
        let mut e = env("conflict");
        let a = make_pkg(&e.dir, "a", "1-1", "", &[], &[("usr/", None), ("usr/bin/", None), ("usr/bin/tool", Some(b"a"))]);
        let plan = resolve::install(&[], &[sp(&a)], &["a".into()]).unwrap();
        apply(&mut e, &plan, &[&a]);
        let b = make_pkg(&e.dir, "b", "1-1", "", &[], &[("usr/", None), ("usr/bin/", None), ("usr/bin/b", Some(b"b")), ("usr/bin/tool", Some(b"b"))]);
        std::fs::write(e.root.join("usr/bin/stray"), b"x").unwrap();
        let c = make_pkg(&e.dir, "c", "1-1", "", &[], &[("usr/", None), ("usr/bin/", None), ("usr/bin/stray", Some(b"c"))]);
        let installed = e.db.packages().unwrap();
        for (p, msg) in [(&b, "belongs to a"), (&c, "isn't owned by any package")] {
            let plan = resolve::install(&installed, &[sp(p)], &[sp(p).pkg.name]).unwrap();
            let files: HashMap<String, PathBuf> = [(sp(p).pkg.name, p.to_path_buf())].into();
            let err = commit(&e.cfg, &e.root, &mut e.db, &plan, &files, &Options { run_scripts: false, command: "test".into(), ..Default::default() }).unwrap_err().to_string();
            assert!(err.contains(msg), "{err}");
        }
        assert!(!e.root.join("usr/bin/b").exists(), "nothing of b was written");
        assert_eq!(std::fs::read(e.root.join("usr/bin/tool")).unwrap(), b"a");
        let root = e.root.clone();
        let cfg = e.cfg.clone();
        assert!(std::thread::spawn(move || Lock::take(&cfg, &root).is_ok()).join().unwrap(), "lock released after a failure");
        let _ = std::fs::remove_dir_all(&e.dir);
    }

    #[test]
    fn interrupted_transaction_is_finished_by_the_next() {
        let mut e = env("crash");
        let p = make_pkg(&e.dir, "p", "1-1", "", &[], &[("usr/", None), ("usr/bin/", None), ("usr/bin/p", Some(b"p")), ("usr/bin/q", Some(b"q"))]);
        // A transaction for p started, wrote one file, and the power went.
        e.db.begin_tx("install p", &["p".into()]).unwrap();
        std::fs::create_dir_all(e.root.join("usr/bin")).unwrap();
        std::fs::write(e.root.join("usr/bin/p"), b"half").unwrap();
        let mut fresh = Db::open_rw(&e.root.join("var/lib/native/native.db")).unwrap();
        assert!(fresh.interrupted().unwrap().is_some());
        let plan = resolve::install(&[], &[sp(&p)], &["p".into()]).unwrap();
        let files: HashMap<String, PathBuf> = [("p".to_string(), p.clone())].into();
        commit(&e.cfg, &e.root, &mut fresh, &plan, &files, &Options { run_scripts: false, command: "install p".into(), ..Default::default() }).unwrap();
        assert_eq!(std::fs::read(e.root.join("usr/bin/p")).unwrap(), b"p");
        assert!(fresh.interrupted().unwrap().is_none());
        let t = fresh.last_tx().unwrap().unwrap();
        assert_eq!((t.status.as_str(), t.changes.len()), ("done", 1));
        // A stray file with no interrupted transaction behind it is still a conflict.
        std::fs::write(e.root.join("usr/bin/stray"), b"x").unwrap();
        let s = make_pkg(&e.dir, "s", "1-1", "", &[], &[("usr/", None), ("usr/bin/", None), ("usr/bin/stray", Some(b"s"))]);
        let plan = resolve::install(&fresh.packages().unwrap(), &[sp(&s)], &["s".into()]).unwrap();
        let files: HashMap<String, PathBuf> = [("s".to_string(), s.clone())].into();
        assert!(commit(&e.cfg, &e.root, &mut fresh, &plan, &files, &Options { run_scripts: false, command: "install s".into(), ..Default::default() }).is_err());
        let _ = std::fs::remove_dir_all(&e.dir);
    }

    #[test]
    fn file_moves_to_a_new_package_installed_first() {
        // The scx case: tools moves out of scheds into a package that's new.
        let mut e = env("move-new");
        let a1 = make_pkg(&e.dir, "scheds", "1-1", "", &[], &[("usr/", None), ("usr/bin/", None), ("usr/bin/tui", Some(b"1")), ("usr/bin/sched", Some(b"1"))]);
        let plan = resolve::install(&[], &[sp(&a1)], &["scheds".into()]).unwrap();
        apply(&mut e, &plan, &[&a1]);
        let a2 = make_pkg(&e.dir, "scheds", "2-1", "depends = [\"tools\"]\n", &[], &[("usr/", None), ("usr/bin/", None), ("usr/bin/sched", Some(b"2"))]);
        let b = make_pkg(&e.dir, "tools", "2-1", "", &[], &[("usr/", None), ("usr/bin/", None), ("usr/bin/tui", Some(b"2"))]);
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
        let v1 = make_pkg(&e.dir, "t", "1-1", "", &[], &[("usr/", None), ("usr/lib/", None), ("usr/lib/plugin", Some(b"file")), ("usr/lib/data/", None), ("usr/lib/data/a", Some(b"a"))]);
        let plan = resolve::install(&[], &[sp(&v1)], &["t".into()]).unwrap();
        apply(&mut e, &plan, &[&v1]);
        // plugin becomes a directory, data becomes a file.
        let v2 = make_pkg(&e.dir, "t", "2-1", "", &[], &[("usr/", None), ("usr/lib/", None), ("usr/lib/plugin/", None), ("usr/lib/plugin/x.so", Some(b"x")), ("usr/lib/data", Some(b"now a file"))]);
        let installed = e.db.packages().unwrap();
        let plan = resolve::update(&installed, &[sp(&v2)], &[]).unwrap();
        apply(&mut e, &plan, &[&v2]);
        assert_eq!(std::fs::read(e.root.join("usr/lib/plugin/x.so")).unwrap(), b"x");
        assert_eq!(std::fs::read(e.root.join("usr/lib/data")).unwrap(), b"now a file");
        // A directory with something of yours in it isn't swept away.
        let v3 = make_pkg(&e.dir, "t", "3-1", "", &[], &[("usr/", None), ("usr/lib/", None), ("usr/lib/plugin", Some(b"file again")), ("usr/lib/data", Some(b"f"))]);
        std::fs::write(e.root.join("usr/lib/plugin/mine"), b"mine").unwrap();
        let installed = e.db.packages().unwrap();
        let plan = resolve::update(&installed, &[sp(&v3)], &[]).unwrap();
        let files: HashMap<String, PathBuf> = [("t".to_string(), v3.clone())].into();
        let err = commit(&e.cfg, &e.root, &mut e.db, &plan, &files, &Options { run_scripts: false, command: "t".into(), ..Default::default() }).unwrap_err().to_string();
        assert!(err.contains("usr/lib/plugin"), "{err}");
        assert_eq!(std::fs::read(e.root.join("usr/lib/plugin/mine")).unwrap(), b"mine");
        let _ = std::fs::remove_dir_all(&e.dir);
    }

    #[test]
    fn files_move_between_upgraded_packages() {
        let mut e = env("move");
        let a1 = make_pkg(&e.dir, "a", "1-1", "", &[], &[("usr/", None), ("usr/lib/", None), ("usr/lib/x.so", Some(b"1"))]);
        let b1 = make_pkg(&e.dir, "b", "1-1", "", &[], &[("usr/", None), ("usr/lib/", None), ("usr/lib/b.so", Some(b"1"))]);
        let plan = resolve::install(&[], &[sp(&a1), sp(&b1)], &["a".into(), "b".into()]).unwrap();
        apply(&mut e, &plan, &[&a1, &b1]);
        // x.so moves from a to b.
        let a2 = make_pkg(&e.dir, "a", "2-1", "", &[], &[("usr/", None), ("usr/lib/", None), ("usr/lib/a.so", Some(b"2"))]);
        let b2 = make_pkg(&e.dir, "b", "2-1", "", &[], &[("usr/", None), ("usr/lib/", None), ("usr/lib/b.so", Some(b"2")), ("usr/lib/x.so", Some(b"2"))]);
        let installed = e.db.packages().unwrap();
        let plan = resolve::update(&installed, &[sp(&a2), sp(&b2)], &[]).unwrap();
        apply(&mut e, &plan, &[&a2, &b2]);
        assert_eq!(std::fs::read(e.root.join("usr/lib/x.so")).unwrap(), b"2", "b's copy stays even though a dropped it");
        assert_eq!(e.db.owners("usr/lib/x.so").unwrap(), ["b"]);
        let _ = std::fs::remove_dir_all(&e.dir);
    }

    fn try_apply(e: &mut Env, plan: &Plan, pkgs: &[&Path]) -> Result<Outcome> {
        let files: HashMap<String, PathBuf> = pkgs.iter().map(|p| (PkgFile::read(p).unwrap().info.name, p.to_path_buf())).collect();
        commit(&e.cfg, &e.root, &mut e.db, plan, &files, &Options { run_scripts: false, command: "test".into(), ..Default::default() })
    }

    #[test]
    fn skipped_paths_are_not_owned() {
        let mut e = env("skipown");
        e.cfg.skip = vec!["usr/share/x/*".into()];
        let v1 = make_pkg(&e.dir, "f", "1-1", "", &[], &[("usr/", None), ("usr/share/", None), ("usr/share/x/", None), ("usr/share/x/a", Some(b"a")), ("usr/bin/l", Some(b"=>usr/share/x/a"))]);
        std::fs::create_dir_all(e.root.join("usr/share/x")).unwrap();
        std::fs::write(e.root.join("usr/share/x/a"), b"mine").unwrap();
        let plan = resolve::install(&[], &[sp(&v1)], &["f".into()]).unwrap();
        apply(&mut e, &plan, &[&v1]);
        assert!(e.db.owners("usr/share/x/a").unwrap().is_empty());
        assert!(!e.root.join("usr/bin/l").exists(), "a link to a skipped file is skipped too");
        let plan = resolve::remove(&e.db.packages().unwrap(), &["f".into()], Default::default(), &[]).unwrap();
        apply(&mut e, &plan, &[]);
        assert_eq!(std::fs::read(e.root.join("usr/share/x/a")).unwrap(), b"mine");
        let _ = std::fs::remove_dir_all(&e.dir);
    }

    #[test]
    fn keep_files_are_saved_on_removal() {
        let mut e = env("keeprm");
        e.cfg.keep = vec!["etc/thing".into(), "etc/other".into()];
        let v1 = make_pkg(&e.dir, "f", "1-1", "", &[], &[("etc/", None), ("etc/thing", Some(b"1")), ("etc/other", Some(b"1"))]);
        let plan = resolve::install(&[], &[sp(&v1)], &["f".into()]).unwrap();
        apply(&mut e, &plan, &[&v1]);
        assert_eq!(std::fs::read(e.root.join("etc/thing")).unwrap(), b"1");
        std::fs::write(e.root.join("etc/thing"), b"edited").unwrap();
        std::fs::write(e.root.join("etc/thing.saved"), b"older").unwrap();
        let plan = resolve::remove(&e.db.packages().unwrap(), &["f".into()], Default::default(), &[]).unwrap();
        let out = apply(&mut e, &plan, &[]);
        assert_eq!(std::fs::read(e.root.join("etc/thing.saved.1")).unwrap(), b"edited");
        assert_eq!(std::fs::read(e.root.join("etc/thing.saved")).unwrap(), b"older", "an earlier .saved isn't overwritten");
        assert!(!e.root.join("etc/other").exists(), "an unchanged keep file goes");
        assert_eq!(out.saved_configs, ["/etc/thing.saved.1"]);

        // Undoing the removal puts it back, and leaves the older one alone.
        let plan = resolve::install(&[], &[sp(&v1)], &["f".into()]).unwrap();
        apply(&mut e, &plan, &[&v1]);
        let later = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_secs() as i64 + 100;
        assert!(restore_saved(&e.cfg, &e.root, &e.db, &["f".into()], later).unwrap().is_empty(), "from an earlier removal");
        assert_eq!(restore_saved(&e.cfg, &e.root, &e.db, &["f".into()], 0).unwrap(), ["/etc/thing"]);
        assert_eq!(std::fs::read(e.root.join("etc/thing")).unwrap(), b"edited");
        assert_eq!(std::fs::read(e.root.join("etc/thing.saved")).unwrap(), b"older");
        assert!(restore_saved(&e.cfg, &e.root, &e.db, &["f".into()], 0).unwrap().is_empty(), "one that differs from the default stays");
        let _ = std::fs::remove_dir_all(&e.dir);
    }

    #[test]
    fn check_finds_what_changed() {
        use crate::check::{Problem, check};
        let mut e = env("check");
        let v1 = make_pkg(&e.dir, "f", "1-1", "backup = [\"etc/f.conf\"]\n", &[], &[("etc/", None), ("etc/f.conf", Some(b"default")), ("usr/", None), ("usr/bin/", None), ("usr/bin/f", Some(b"bin")), ("usr/bin/g", Some(b"g"))]);
        let plan = resolve::install(&[], &[sp(&v1)], &["f".into()]).unwrap();
        apply(&mut e, &plan, &[&v1]);
        let p = e.db.package("f").unwrap().unwrap();
        assert!(check(&e.cfg, &e.root, &p, Some(&v1)).unwrap().is_empty());
        std::fs::write(e.root.join("usr/bin/f"), b"tampered").unwrap();
        std::fs::write(e.root.join("etc/f.conf"), b"mine").unwrap();
        std::fs::remove_file(e.root.join("usr/bin/g")).unwrap();
        let quick = check(&e.cfg, &e.root, &p, None).unwrap();
        assert_eq!(quick, [Problem::Missing("/usr/bin/g".into())]);
        let mut full = check(&e.cfg, &e.root, &p, Some(&v1)).unwrap();
        full.sort_by_key(|x| format!("{x:?}"));
        assert_eq!(full, [Problem::Changed("/usr/bin/f".into()), Problem::Config("/etc/f.conf".into()), Problem::Missing("/usr/bin/g".into())]);
        let _ = std::fs::remove_dir_all(&e.dir);
    }

    #[test]
    fn check_leaves_unreadable_files_and_placeholder_links_alone() {
        use crate::check::{Problem, check};
        use std::os::unix::fs::{PermissionsExt, symlink};
        let mut e = env("checkquiet");
        let v1 = make_pkg(&e.dir, "f", "1-1", "", &[], &[("usr/", None), ("usr/bin/", None), ("usr/bin/f", Some(b"bin"))]);
        let plan = resolve::install(&[], &[sp(&v1)], &["f".into()]).unwrap();
        apply(&mut e, &plan, &[&v1]);
        let p = e.db.package("f").unwrap().unwrap();
        let f = e.root.join("usr/bin/f");
        let mode = f.metadata().unwrap().permissions().mode() & 0o7777;
        std::fs::set_permissions(&f, std::fs::Permissions::from_mode(0o000)).unwrap();
        if std::fs::File::open(&f).is_err() {
            assert_eq!(check(&e.cfg, &e.root, &p, Some(&v1)).unwrap(), [Problem::Mode("/usr/bin/f".into(), 0, mode), Problem::Unreadable("/usr/bin/f".into())]);
        }

        let pkg = e.dir.join("links.tar.zst");
        let mut tar = tar::Builder::new(zstd::Encoder::new(std::fs::File::create(&pkg).unwrap(), 3).unwrap());
        for (name, to) in [("files/usr/bin/placeholder", "/dev/null"), ("files/usr/bin/link", "f")] {
            let mut h = tar::Header::new_gnu();
            h.set_entry_type(tar::EntryType::Symlink);
            h.set_size(0);
            tar.append_link(&mut h, name, to).unwrap();
        }
        tar.into_inner().unwrap().finish().unwrap();
        for l in ["placeholder", "link"] {
            symlink("elsewhere", e.root.join("usr/bin").join(l)).unwrap();
        }
        let links = check(&e.cfg, &e.root, &p, Some(&pkg)).unwrap();
        assert_eq!(links, [Problem::Config("/usr/bin/placeholder".into()), Problem::Link("/usr/bin/link".into(), "elsewhere".into(), "f".into())]);
        let _ = std::fs::remove_dir_all(&e.dir);
    }

    #[test]
    fn purge_removes_changed_configs_too() {
        let mut e = env("purge");
        let v1 = make_pkg(&e.dir, "f", "1-1", "backup = [\"etc/f.conf\"]\n", &[], &[("etc/", None), ("etc/f.conf", Some(b"default"))]);
        let plan = resolve::install(&[], &[sp(&v1)], &["f".into()]).unwrap();
        apply(&mut e, &plan, &[&v1]);
        std::fs::write(e.root.join("etc/f.conf"), b"edited").unwrap();
        let how = resolve::RemoveHow { purge: true, ..Default::default() };
        let plan = resolve::remove(&e.db.packages().unwrap(), &["f".into()], how, &[]).unwrap();
        let going = purged_configs(&e.cfg, &e.root, &e.db, &plan).unwrap();
        assert_eq!(going.len(), 1);
        assert_eq!((going[0].path.as_str(), going[0].package.as_str(), going[0].changed), ("/etc/f.conf", "f", true));
        let out = apply(&mut e, &plan, &[]);
        assert!(!e.root.join("etc/f.conf").exists());
        assert!(!e.root.join("etc/f.conf.saved").exists());
        assert!(out.saved_configs.is_empty());
        let _ = std::fs::remove_dir_all(&e.dir);
    }

    #[test]
    fn a_replacing_package_keeps_your_config() {
        let mut e = env("replcfg");
        let a = make_pkg(&e.dir, "foo", "1-1", "backup = [\"etc/foo.conf\", \"etc/plain.conf\"]\n", &[], &[("etc/", None), ("etc/foo.conf", Some(b"default\n")), ("etc/plain.conf", Some(b"old\n")), ("usr/", None), ("usr/lib/", None), ("usr/lib/libfoo.so", Some(b"1"))]);
        let plan = resolve::install(&[], &[sp(&a)], &["foo".into()]).unwrap();
        apply(&mut e, &plan, &[&a]);
        std::fs::write(e.root.join("etc/foo.conf"), b"mine\n").unwrap();
        let g = make_pkg(&e.dir, "foo-git", "2-1", "backup = [\"etc/foo.conf\", \"etc/plain.conf\"]\nprovides = [\"foo\"]\nconflicts = [\"foo\"]\n", &[], &[("etc/", None), ("etc/foo.conf", Some(b"default\n")), ("etc/plain.conf", Some(b"new\n")), ("usr/", None), ("usr/lib/", None), ("usr/lib/libfoo.so", Some(b"2"))]);
        let plan = resolve::install(&e.db.packages().unwrap(), &[sp(&g)], &["foo-git".into()]).unwrap();
        assert_eq!(plan.remove.len(), 1);
        let out = apply(&mut e, &plan, &[&g]);
        assert_eq!(std::fs::read(e.root.join("etc/foo.conf")).unwrap(), b"mine\n");
        assert!(!e.root.join("etc/foo.conf.saved").exists());
        assert_eq!(std::fs::read(e.root.join("etc/plain.conf")).unwrap(), b"new\n", "an unchanged config follows the new default");
        assert_eq!(std::fs::read(e.root.join("usr/lib/libfoo.so")).unwrap(), b"2");
        assert!(out.saved_configs.is_empty());
        assert_eq!(e.db.owners("etc/foo.conf").unwrap(), ["foo-git"]);
        let _ = std::fs::remove_dir_all(&e.dir);
    }

    #[test]
    fn a_file_on_another_new_packages_directory_is_a_conflict() {
        let mut e = env("newfd");
        let a = make_pkg(&e.dir, "a", "1-1", "", &[], &[("usr/", None), ("usr/x/", None), ("usr/x/lib.so", Some(b"a"))]);
        let b = make_pkg(&e.dir, "b", "1-1", "", &[], &[("usr/", None), ("usr/x", Some(b"b"))]);
        let plan = resolve::install(&[], &[sp(&a), sp(&b)], &["a".into(), "b".into()]).unwrap();
        let err = try_apply(&mut e, &plan, &[&a, &b]).unwrap_err().to_string();
        assert!(err.contains("where a has a directory"), "{err}");
        assert!(!e.root.join("usr/x").exists(), "nothing written");
        let _ = std::fs::remove_dir_all(&e.dir);
    }

    #[test]
    fn hard_links_to_config_files_go_to_the_defaults() {
        let mut e = env("hlcfg");
        let a = make_pkg(&e.dir, "a", "1-1", "backup = [\"etc/a.conf\"]\n", &[], &[("etc/", None), ("etc/a.conf", Some(b"d\n")), ("usr/", None), ("usr/share/", None), ("usr/share/a.conf", Some(b"=>etc/a.conf"))]);
        std::fs::create_dir_all(e.root.join("etc")).unwrap();
        std::fs::write(e.root.join("etc/a.conf"), b"mine\n").unwrap();
        let plan = resolve::install(&[], &[sp(&a)], &["a".into()]).unwrap();
        apply(&mut e, &plan, &[&a]);
        assert_eq!(std::fs::read(e.root.join("usr/share/a.conf")).unwrap(), b"d\n");
        assert_eq!(std::fs::read(e.root.join("etc/a.conf")).unwrap(), b"mine\n");
        let _ = std::fs::remove_dir_all(&e.dir);
    }

    #[test]
    fn the_lock_is_exclusive_and_reentrant() {
        let e = env("lock");
        let cfg = Config::default();
        let held = Lock::take(&cfg, &e.root).unwrap();
        let again = Lock::take(&cfg, &e.root).unwrap();
        drop(again);
        let root = e.root.clone();
        let other = std::thread::spawn(move || Lock::take(&Config::default(), &root).map(|_| ()).unwrap_err().to_string()).join().unwrap();
        assert!(other.contains("another native is running"), "{other}");
        drop(held);
        drop(Lock::take(&cfg, &e.root).unwrap());
        let _ = std::fs::remove_dir_all(&e.dir);
    }

    #[test]
    fn a_skipped_config_the_old_record_owns_stays_yours() {
        let mut e = env("skipcfg");
        let files = |v: &'static [u8]| -> Vec<(&'static str, Option<&'static [u8]>)> { vec![("etc/", None), ("etc/u.toml", Some(v)), ("usr/", None), ("usr/bin/", None), ("usr/bin/u", Some(v))] };
        let v1 = make_pkg(&e.dir, "u", "1-1", "backup = [\"etc/u.toml\"]\n", &[], &files(b"1"));
        let plan = resolve::install(&[], &[sp(&v1)], &["u".into()]).unwrap();
        apply(&mut e, &plan, &[&v1]);
        // The record lists the file, yours is on disk.
        std::fs::write(e.root.join("etc/u.toml"), b"mine").unwrap();
        e.cfg.skip = vec!["etc/u.toml".into()];
        let v2 = make_pkg(&e.dir, "u", "2-1", "backup = [\"etc/u.toml\"]\n", &[], &files(b"2"));
        let plan = resolve::update(&e.db.packages().unwrap(), &[sp(&v2)], &[]).unwrap();
        let out = apply(&mut e, &plan, &[&v2]);
        assert_eq!(std::fs::read(e.root.join("etc/u.toml")).unwrap(), b"mine");
        assert!(out.saved_configs.is_empty() && !e.root.join("etc/u.toml.saved").exists());
        let plan = resolve::remove(&e.db.packages().unwrap(), &["u".into()], Default::default(), &[]).unwrap();
        apply(&mut e, &plan, &[]);
        assert_eq!(std::fs::read(e.root.join("etc/u.toml")).unwrap(), b"mine");
        let _ = std::fs::remove_dir_all(&e.dir);
    }
}
