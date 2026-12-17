//! Apps: a program and everything it needs, installed into its own root
//! under /var/lib/native/apps/<name> and run with bwrap. Files that are the
//! same in several apps are stored once (hard links through the store).
//! To the desktop an app looks like a Flatpak app with the same id: it
//! gets a /.flatpak-info, so the portals (file chooser, screen sharing,
//! their permissions) treat it the same, and its data stays where
//! Flatpak kept it, in ~/.var/app/<id>.

use anyhow::{Context, Result, bail};
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
use std::io::Read;
use std::os::unix::fs::{MetadataExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::process::Command;

/// Every app's root, and the store.
pub const DIR: &str = "/var/lib/native/apps";
/// What an app's root leaves out of every package: nothing runs from these.
pub const SKIP: [&str; 6] = ["usr/include/*", "usr/share/doc/*", "usr/share/man/*", "usr/share/info/*", "usr/share/gtk-doc/*", "usr/lib/pkgconfig/*"];
/// Each app's default settings, shipped with native.
pub const DEFAULTS: &str = "/usr/share/native/apps";
/// Your changes to them, and settings for apps native has no defaults for.
pub const SETTINGS: &str = "/etc/native/apps";
/// Where launchers and icons go for the desktop to find.
pub const EXPORTS: &str = "/usr/local/share";

pub fn root(name: &str) -> PathBuf {
    Path::new(DIR).join(name)
}

pub fn db_path(name: &str) -> PathBuf {
    root(name).join("var/lib/native/native.db")
}

pub fn store() -> PathBuf {
    Path::new(DIR).join(".store")
}

fn roots() -> Vec<String> {
    let mut names: Vec<String> = std::fs::read_dir(DIR)
        .into_iter()
        .flatten()
        .flatten()
        .filter(|e| e.path().join("var/lib/native/native.db").exists())
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .filter(|n| !n.starts_with('.'))
        .collect();
    names.sort();
    names
}

fn empty(name: &str) -> bool {
    crate::db::Db::open(&db_path(name)).and_then(|d| d.packages()).is_ok_and(|p| p.is_empty())
}

/// The apps installed, by name. A root nothing went into (a first install
/// stopped partway) isn't one.
pub fn list() -> Vec<String> {
    roots().into_iter().filter(|n| !empty(n)).collect()
}

/// Delete roots nothing went into. Call with the lock held.
pub fn remove_empty() {
    for n in roots().into_iter().filter(|n| empty(n)) {
        let _ = std::fs::remove_dir_all(root(&n));
    }
}

/// What an app may use. Everything is off unless allowed.
#[derive(Debug, Clone, Default, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Allow {
    /// The compositor.
    pub wayland: bool,
    /// PipeWire and PulseAudio.
    pub audio: bool,
    /// The graphics card (/dev/dri).
    pub gpu: bool,
    pub network: bool,
    /// Cameras (/dev/video*), for apps that don't go through the camera portal.
    pub camera: bool,
    /// Devices: "all", "input" (controllers, /dev/input and /dev/hidraw*).
    pub devices: Vec<String>,
    /// Host paths: "home", "host" (home and removable drives), "~/Downloads",
    /// "/mnt"…, read-write unless followed by ":ro".
    pub files: Vec<String>,
    /// Paths in the app's data folder seen at the same place in your home
    /// (Flatpak's --persist): ".zoom" puts ~/.var/app/<id>/.zoom at ~/.zoom.
    pub persistent: Vec<String>,
    /// Session bus names it may talk to, beyond the portals.
    pub dbus: Vec<String>,
    /// Session bus names it may own, beyond its own id.
    pub dbus_own: Vec<String>,
    /// System bus names it may talk to.
    pub system_dbus: Vec<String>,
}

/// An app's settings: the defaults native ships, with your changes over them.
#[derive(Debug, Clone, Default, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct App {
    #[serde(skip)]
    pub name: String,
    /// The package it runs (default: its name).
    pub package: String,
    /// Its id, as Flatpak and the portals know it.
    pub id: String,
    /// What `native run` starts (default: its launcher's command).
    pub command: Vec<String>,
    /// Its package wraps the vendor's own binary, though its name doesn't end in -bin.
    pub vendor: bool,
    /// No /.flatpak-info inside: for a program that acts differently when it
    /// finds one (Steam asks for Flatpak's own services). The portals then
    /// treat it as a program outside any sandbox.
    pub no_flatpak_info: bool,
    /// Put in front of whatever it starts, launchers included: a helper that
    /// has to be up first, ending in `exec "$@"`.
    pub wrap: Vec<String>,
    /// More packages in its root (a Qt style, a Vulkan driver).
    pub with: Vec<String>,
    /// Which to take when several packages provide what it needs (jack: pipewire-jack).
    pub prefer: Vec<String>,
    /// A host folder with a GPU driver's own libraries, for a driver whose
    /// libraries must match the host's kernel module (NVIDIA): apps allowed the
    /// GPU see it at /run/host/gpu, with lib/, lib32/, egl_vendor.d/,
    /// egl_external_platform.d/, gbm/ and vulkan/icd.d/ inside. Set in global.toml.
    pub gpu_driver: String,
    pub allow: Allow,
    pub env: BTreeMap<String, String>,
}

impl App {
    /// The app's data folder, Flatpak's place for it.
    pub fn data(&self, home: &Path) -> PathBuf {
        home.join(".var/app").join(&self.id)
    }

    /// The packages its root has on purpose.
    pub fn packages(&self, global: &App) -> Vec<String> {
        let mut v = vec![self.package.clone()];
        // global's are the GPU's drivers: only for an app allowed the GPU.
        if self.allow.gpu {
            v.extend(global.with.iter().cloned());
        }
        v.extend(self.with.iter().cloned());
        v.dedup();
        v
    }
}

fn read_table(path: &Path) -> Result<Option<toml::Table>> {
    match std::fs::read_to_string(path) {
        Ok(t) => Ok(Some(t.parse::<toml::Table>().with_context(|| format!("reading {}", path.display()))?)),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e).with_context(|| format!("reading {}", path.display())),
    }
}

/// `over`'s keys replace `base`'s; tables merge key by key.
fn merge(base: &mut toml::Table, over: toml::Table) {
    for (k, v) in over {
        match (base.get_mut(&k), v) {
            (Some(toml::Value::Table(b)), toml::Value::Table(o)) => merge(b, o),
            (_, v) => {
                base.insert(k, v);
            }
        }
    }
}

/// `new`'s keys that differ from `base`: what a settings file needs to hold.
fn difference(base: &toml::Table, new: &toml::Table) -> toml::Table {
    let mut out = toml::Table::new();
    for (k, v) in new {
        match (base.get(k), v) {
            (Some(toml::Value::Table(b)), toml::Value::Table(n)) => {
                let d = difference(b, n);
                if !d.is_empty() {
                    out.insert(k.clone(), toml::Value::Table(d));
                }
            }
            (Some(b), n) if b == n => {}
            _ => {
                out.insert(k.clone(), v.clone());
            }
        }
    }
    out
}

fn defaults_table(name: &str, defaults: &Path) -> Result<toml::Table> {
    Ok(read_table(&defaults.join(format!("{name}.toml")))?.unwrap_or_default())
}

/// What every app gets: `global.toml` in either place.
pub fn global() -> Result<App> {
    load_from("global", Path::new(DEFAULTS), Path::new(SETTINGS))
}

/// An app's settings. One native has no defaults for and you haven't
/// written gets plain ones: its package, the screen, sound, the GPU.
pub fn load(name: &str) -> Result<App> {
    load_from(name, Path::new(DEFAULTS), Path::new(SETTINGS))
}

/// Whether native or you have settings for this name.
pub fn known(name: &str) -> bool {
    [DEFAULTS, SETTINGS].iter().any(|d| Path::new(d).join(format!("{name}.toml")).exists())
}

/// Whether native ships defaults for this name.
pub fn known_default(name: &str) -> bool {
    Path::new(DEFAULTS).join(format!("{name}.toml")).exists()
}

fn load_from(name: &str, defaults: &Path, settings: &Path) -> Result<App> {
    let mut t = defaults_table(name, defaults)?;
    let have_any = !t.is_empty() || settings.join(format!("{name}.toml")).exists();
    if let Some(o) = read_table(&settings.join(format!("{name}.toml")))? {
        merge(&mut t, o);
    }
    let mut app: App = toml::Value::Table(t).try_into().with_context(|| format!("{name}'s settings"))?;
    app.name = name.to_string();
    if name == "global" {
        return Ok(app);
    }
    if !have_any {
        app.allow = Allow { wayland: true, audio: true, gpu: true, ..Allow::default() };
    }
    if app.package.is_empty() {
        app.package = name.to_string();
    }
    if app.id.is_empty() {
        app.id = format!("native.{name}");
    }
    Ok(app)
}

/// Write `app` as your settings: only what differs from the defaults.
pub fn save(app: &App) -> Result<()> {
    save_to(app, Path::new(DEFAULTS), Path::new(SETTINGS))
}

fn save_to(app: &App, defaults: &Path, settings: &Path) -> Result<()> {
    let shipped = !defaults_table(&app.name, defaults)?.is_empty();
    let toml::Value::Table(new) = toml::Value::try_from(app)? else { bail!("settings aren't a table") };
    // Against the defaults as loaded, so unset keys count as their default value.
    let diff = if shipped {
        let none = defaults.join(".no-settings");
        let toml::Value::Table(base) = toml::Value::try_from(load_from(&app.name, defaults, &none)?)? else { bail!("settings aren't a table") };
        difference(&base, &new)
    } else {
        // An app native has no defaults for keeps its whole settings.
        new
    };
    std::fs::create_dir_all(settings)?;
    let path = settings.join(format!("{}.toml", app.name));
    if diff.is_empty() {
        let _ = std::fs::remove_file(&path);
        return Ok(());
    }
    std::fs::write(&path, toml::to_string(&diff)?)?;
    Ok(())
}

/// Grant (`on`) or take back a permission: "wayland", "audio", "gpu",
/// "network", "camera", or "files", "devices", "persistent", "dbus",
/// "dbus_own", "system_dbus" with a value.
pub fn set(app: &mut App, perm: &str, value: Option<&str>, on: bool) -> Result<()> {
    let a = &mut app.allow;
    let flag = match perm {
        "wayland" => Some(&mut a.wayland),
        "audio" => Some(&mut a.audio),
        "gpu" => Some(&mut a.gpu),
        "network" => Some(&mut a.network),
        "camera" => Some(&mut a.camera),
        _ => None,
    };
    if let Some(f) = flag {
        if value.is_some() {
            bail!("{perm} takes no value");
        }
        *f = on;
        return Ok(());
    }
    let list = match perm {
        "files" => &mut a.files,
        "devices" => &mut a.devices,
        "persistent" => &mut a.persistent,
        "dbus" => &mut a.dbus,
        "dbus_own" => &mut a.dbus_own,
        "system_dbus" => &mut a.system_dbus,
        _ => bail!("no permission called {perm}: wayland, audio, gpu, network, camera, files, devices, persistent, dbus, dbus_own, system_dbus"),
    };
    let Some(v) = value else { bail!("{perm} needs a value, e.g. `{perm} ~/Documents`") };
    if on {
        if !list.iter().any(|x| x == v) {
            list.push(v.to_string());
        }
    } else {
        let before = list.len();
        list.retain(|x| x != v && x.trim_end_matches(":ro") != v);
        if list.len() == before {
            bail!("{} has no {perm} {v}", app.name);
        }
    }
    Ok(())
}

/// Store a file just written into an app root: if the store has the same
/// file (content, mode, owner, xattrs), link that instead; else add it.
pub fn share(store: &Path, path: &Path) -> Result<()> {
    let meta = path.symlink_metadata()?;
    if !meta.is_file() {
        return Ok(());
    }
    let mut h = Sha256::new();
    let mut f = std::fs::File::open(path)?;
    let mut buf = vec![0u8; 1 << 16];
    loop {
        let n = f.read(&mut buf)?;
        if n == 0 {
            break;
        }
        h.update(&buf[..n]);
    }
    h.update(format!("\0{:o}\0{}\0{}", meta.mode() & 0o7777, meta.uid(), meta.gid()).as_bytes());
    for (k, v) in xattrs(path) {
        h.update(k.as_bytes());
        h.update(b"\0");
        h.update(&v);
    }
    let key: String = h.finalize().iter().map(|b| format!("{b:02x}")).collect();
    let dir = store.join(&key[..2]);
    std::fs::create_dir_all(&dir)?;
    let stored = dir.join(&key);
    if stored.exists() {
        let tmp = path.with_file_name(format!(".native-share-{}", std::process::id()));
        let _ = std::fs::remove_file(&tmp);
        std::fs::hard_link(&stored, &tmp)?;
        std::fs::rename(&tmp, path)?;
    } else if let Err(e) = std::fs::hard_link(path, &stored)
        && e.kind() != std::io::ErrorKind::AlreadyExists
    {
        return Err(e.into());
    }
    Ok(())
}

fn xattrs(path: &Path) -> Vec<(String, Vec<u8>)> {
    use std::os::unix::ffi::OsStrExt;
    let Ok(p) = std::ffi::CString::new(path.as_os_str().as_bytes()) else { return vec![] };
    let mut names = vec![0u8; 4096];
    // SAFETY: p is NUL-terminated; names is a writable buffer of the given size.
    let n = unsafe { libc::llistxattr(p.as_ptr(), names.as_mut_ptr().cast(), names.len()) };
    if n <= 0 {
        return vec![];
    }
    let mut out = vec![];
    for name in names[..n as usize].split(|&b| b == 0).filter(|s| !s.is_empty()) {
        let Ok(cn) = std::ffi::CString::new(name) else { continue };
        let mut val = vec![0u8; 4096];
        // SAFETY: as above; val is writable for its length.
        let m = unsafe { libc::lgetxattr(p.as_ptr(), cn.as_ptr(), val.as_mut_ptr().cast(), val.len()) };
        if m >= 0 {
            val.truncate(m as usize);
            out.push((String::from_utf8_lossy(name).into_owned(), val));
        }
    }
    out.sort();
    out
}

/// Drop store files no app links any more. How many, and their size.
pub fn prune_store() -> (usize, u64) {
    prune_store_in(&store())
}

fn prune_store_in(store: &Path) -> (usize, u64) {
    let (mut n, mut size) = (0, 0);
    for d in std::fs::read_dir(store).into_iter().flatten().flatten() {
        for f in std::fs::read_dir(d.path()).into_iter().flatten().flatten() {
            if let Ok(m) = f.path().symlink_metadata()
                && m.nlink() == 1
                && std::fs::remove_file(f.path()).is_ok()
            {
                n += 1;
                size += m.len();
            }
        }
    }
    (n, size)
}

/// An app's size on disk, and how much of it no other app shares.
pub fn size(name: &str) -> (u64, u64) {
    let (mut total, mut own) = (0u64, 0u64);
    let mut todo = vec![root(name)];
    while let Some(d) = todo.pop() {
        for e in std::fs::read_dir(&d).into_iter().flatten().flatten() {
            let Ok(m) = e.path().symlink_metadata() else { continue };
            if m.is_dir() {
                todo.push(e.path());
            } else if m.is_file() {
                total += m.len();
                // One link here and one in the store: only this app has it.
                if m.nlink() <= 2 {
                    own += m.len();
                }
            }
        }
    }
    (total, own)
}

/// Make a fresh or updated root runnable: mount points for the host's
/// files that bwrap puts over its own, and the host's fonts in fontconfig.
pub fn prepare(name: &str) -> Result<()> {
    elogind_as_libsystemd(name);
    let etc = root(name).join("etc");
    std::fs::create_dir_all(&etc)?;
    for f in ["resolv.conf", "hosts", "localtime", "machine-id", "passwd", "group"] {
        let p = etc.join(f);
        if p.symlink_metadata().is_ok_and(|m| m.file_type().is_symlink()) {
            std::fs::remove_file(&p)?;
        }
        if !p.exists() {
            std::fs::write(&p, "")?;
        }
    }
    if etc.join("fonts").is_dir() {
        std::fs::write(
            etc.join("fonts/local.conf"),
            "<?xml version=\"1.0\"?>\n<!DOCTYPE fontconfig SYSTEM \"urn:fontconfig:fonts.dtd\">\n<!-- native: the host's fonts -->\n<fontconfig>\n  <dir>/run/host/fonts</dir>\n  <dir>/run/host/user-fonts</dir>\n</fontconfig>\n",
        )?;
    }
    // What sees /.flatpak-info runs helpers through flatpak-spawn (glycin's
    // image loaders): the app is sandboxed already, so they just run.
    let spawn = root(name).join("usr/bin/flatpak-spawn");
    if spawn.parent().is_some_and(|d| d.is_dir()) {
        std::fs::write(&spawn, FLATPAK_SPAWN)?;
        std::fs::set_permissions(&spawn, std::fs::Permissions::from_mode(0o755))?;
    }
    Ok(())
}

const FLATPAK_SPAWN: &str = r#"#!/bin/sh
# native: the app is sandboxed already; run the command as it is.
while [ $# -gt 0 ]; do
    case "$1" in
        --*) shift ;;
        *) break ;;
    esac
done
if [ "$1" = prlimit ]; then
    shift
    while [ $# -gt 0 ]; do
        case "$1" in
            --as=*) ulimit -v $(( ${1#--as=} / 1024 )) ;;
            --*) ;;
            *) break ;;
        esac
        shift
    done
fi
exec "$@"
"#;

/// The record of what an app exported, for taking it back.
fn exports_file(name: &str) -> PathBuf {
    root(name).join("var/lib/native/exports")
}

/// elogind standing in for systemd's library, as the system has it.
fn elogind_as_libsystemd(name: &str) {
    crate::tx::libsystemd_links(&root(name));
}

/// Put the app's launchers and icons where the desktop looks
/// (/usr/local/share), each launcher starting it with `native run`.
/// The main launcher is named after its id, as Flatpak names it.
pub fn export(app: &App) -> Result<Vec<PathBuf>> {
    unexport(&app.name)?;
    let r = root(&app.name);
    let out = Path::new(EXPORTS);
    let mut written: Vec<PathBuf> = vec![];
    // Only what the app's own package installs: not the launchers of tools that came along (a Qt style's settings).
    let own: std::collections::HashSet<PathBuf> = crate::db::Db::open(&db_path(&app.name))
        .and_then(|db| db.package(&app.package))
        .ok()
        .flatten()
        .map(|p| p.files.iter().map(|f| r.join(f)).collect())
        .unwrap_or_default();
    let mut launchers: Vec<PathBuf> = std::fs::read_dir(r.join("usr/share/applications")).into_iter().flatten().flatten().map(|e| e.path()).filter(|p| p.extension().is_some_and(|x| x == "desktop")).collect();
    if launchers.iter().any(|l| own.contains(l)) {
        launchers.retain(|l| own.contains(l));
    }
    launchers.sort();
    let main = launchers
        .iter()
        .position(|p| {
            let stem = p.file_stem().map(|s| s.to_string_lossy().to_lowercase()).unwrap_or_default();
            stem == app.id.to_lowercase() || stem == app.package.to_lowercase() || stem == app.name.to_lowercase() || stem.ends_with(&format!(".{}", app.package.to_lowercase()))
        })
        .unwrap_or(0);
    for (i, l) in launchers.iter().enumerate() {
        let text = std::fs::read_to_string(l)?;
        if text.lines().any(|x| x.trim() == "NoDisplay=true") && i != main {
            continue;
        }
        let file = if i == main { format!("{}.desktop", app.id) } else { l.file_name().unwrap().to_string_lossy().into_owned() };
        let dest = out.join("applications").join(file);
        std::fs::create_dir_all(dest.parent().unwrap())?;
        std::fs::write(&dest, launcher(&text, app, &r, out, &mut written)?)?;
        written.push(dest);
    }
    // Icons: hicolor and pixmaps, under the same names.
    for sub in ["icons/hicolor", "pixmaps"] {
        let from = r.join("usr/share").join(sub);
        let mut todo = vec![from.clone()];
        while let Some(d) = todo.pop() {
            for e in std::fs::read_dir(&d).into_iter().flatten().flatten() {
                let p = e.path();
                if p.is_dir() {
                    todo.push(p);
                    continue;
                }
                let rel = p.strip_prefix(&from).unwrap();
                if sub == "icons/hicolor" && !rel.components().any(|c| c.as_os_str() == "apps") {
                    continue;
                }
                if !own.is_empty() && !own.contains(&p) {
                    continue;
                }
                let dest = out.join(sub).join(rel);
                if dest.exists() {
                    continue;
                }
                // A link that pointed inside the root, left from before: it leads nowhere here.
                if dest.symlink_metadata().is_ok() {
                    let _ = std::fs::remove_file(&dest);
                }
                std::fs::create_dir_all(dest.parent().unwrap())?;
                // A link to somewhere else in the root (/opt/app/icon.png): the file itself.
                let inside = std::fs::read_link(&p).ok().filter(|t| t.is_absolute()).map(|t| r.join(t.strip_prefix("/").unwrap_or(&t)));
                match inside {
                    Some(real) => {
                        if !real.is_file() {
                            continue;
                        }
                        std::fs::copy(&real, &dest)?;
                    }
                    None => {
                        if std::fs::hard_link(&p, &dest).is_err() {
                            std::fs::copy(&p, &dest)?;
                        }
                    }
                }
                written.push(dest);
            }
        }
    }
    let list: String = written.iter().map(|p| format!("{}\n", p.display())).collect();
    std::fs::write(exports_file(&app.name), list)?;
    refresh_desktop();
    Ok(written)
}

/// A launcher rewritten to start the app with `native run`.
fn launcher(text: &str, app: &App, root: &Path, out: &Path, written: &mut Vec<PathBuf>) -> Result<String> {
    let mut lines = vec![];
    for l in text.lines() {
        if l.starts_with("TryExec=") || l.starts_with("DBusActivatable=") {
            continue;
        }
        if let Some(cmd) = l.strip_prefix("Exec=") {
            lines.push(format!("Exec=native run {} --exec {}", app.name, cmd.trim()));
        } else if let Some(icon) = l.strip_prefix("Icon=").filter(|i| i.starts_with('/')) {
            // An icon by path inside the root: copied out beside the others.
            let src = root.join(icon.trim_start_matches('/'));
            let dest = out.join("pixmaps").join(format!("{}-{}", app.name, Path::new(icon).file_name().map(|f| f.to_string_lossy().into_owned()).unwrap_or_default()));
            if src.is_file() {
                std::fs::create_dir_all(dest.parent().unwrap())?;
                std::fs::copy(&src, &dest)?;
                written.push(dest.clone());
                lines.push(format!("Icon={}", dest.display()));
            } else {
                lines.push(l.to_string());
            }
        } else {
            lines.push(l.to_string());
        }
        if l.trim() == "[Desktop Entry]" {
            lines.push(format!("X-Native-App={}", app.name));
        }
    }
    Ok(lines.join("\n") + "\n")
}

/// Take an app's launchers and icons back.
pub fn unexport(name: &str) -> Result<()> {
    let Ok(list) = std::fs::read_to_string(exports_file(name)) else { return Ok(()) };
    for p in list.lines() {
        let _ = std::fs::remove_file(p);
    }
    let _ = std::fs::remove_file(exports_file(name));
    refresh_desktop();
    Ok(())
}

fn refresh_desktop() {
    let out = Path::new(EXPORTS);
    let quiet = |c: &mut Command| {
        let _ = c.stdout(std::process::Stdio::null()).stderr(std::process::Stdio::null()).status();
    };
    quiet(Command::new("update-desktop-database").arg("-q").arg(out.join("applications")));
    if out.join("icons/hicolor/index.theme").exists() || std::fs::copy("/usr/share/icons/hicolor/index.theme", out.join("icons/hicolor/index.theme")).is_ok() {
        quiet(Command::new("gtk-update-icon-cache").args(["-q", "-t", "-f"]).arg(out.join("icons/hicolor")));
    }
}

/// The program to start when nothing is given: the settings' command, else
/// the main launcher's.
fn default_command(app: &App) -> Result<Vec<String>> {
    if !app.command.is_empty() {
        return Ok(app.command.clone());
    }
    let launcher = Path::new(EXPORTS).join("applications").join(format!("{}.desktop", app.id));
    let text = std::fs::read_to_string(&launcher).with_context(|| format!("{} has no command in its settings and no launcher", app.name))?;
    let exec = text.lines().find_map(|l| l.strip_prefix("Exec=")).context("its launcher has no Exec")?;
    let words: Vec<String> = split_exec(exec).into_iter().filter(|w| !w.starts_with('%')).collect();
    // Past `native run <name> --exec`.
    let at = words.iter().position(|w| w == "--exec").map_or(0, |i| i + 1);
    Ok(words[at..].to_vec())
}

/// A launcher's Exec value split into words (its quoting rules, simplified).
pub fn split_exec(s: &str) -> Vec<String> {
    let mut out = vec![];
    let mut cur = String::new();
    let mut quoted = false;
    let mut chars = s.chars();
    let mut any = false;
    while let Some(c) = chars.next() {
        match c {
            '"' => {
                quoted = !quoted;
                any = true;
            }
            '\\' if quoted => {
                if let Some(n) = chars.next() {
                    cur.push(n);
                }
            }
            ' ' | '\t' if !quoted => {
                if any || !cur.is_empty() {
                    out.push(std::mem::take(&mut cur));
                    any = false;
                }
            }
            c => cur.push(c),
        }
    }
    if any || !cur.is_empty() {
        out.push(cur);
    }
    out
}

struct Env {
    home: PathBuf,
    runtime: PathBuf,
    uid: u32,
    gid: u32,
}

fn env() -> Result<Env> {
    // SAFETY: getuid/getgid can't fail.
    let (uid, gid) = unsafe { (libc::getuid(), libc::getgid()) };
    if uid == 0 {
        bail!("apps run as you, not as root");
    }
    let home = PathBuf::from(std::env::var_os("HOME").context("HOME isn't set")?);
    let runtime = std::env::var_os("XDG_RUNTIME_DIR").map(PathBuf::from).unwrap_or_else(|| PathBuf::from(format!("/run/user/{uid}")));
    Ok(Env { home, runtime, uid, gid })
}

fn expand(p: &str, home: &Path) -> PathBuf {
    match p.strip_prefix("~") {
        Some(rest) => home.join(rest.trim_start_matches('/')),
        None => PathBuf::from(p),
    }
}

/// The two-line passwd and group the app sees: root and you.
fn identity(e: &Env) -> (String, String) {
    let user = std::env::var("USER").unwrap_or_else(|_| "user".into());
    let passwd = format!("root:x:0:0:root:/root:/bin/sh\n{user}:x:{}:{}:{user}:{}:/bin/sh\n", e.uid, e.gid, e.home.display());
    let group = format!("root:x:0:\n{user}:x:{}:\n", e.gid);
    (passwd, group)
}

/// What portals read to know the app: Flatpak's /.flatpak-info.
fn flatpak_info(app: &App, e: &Env, instance: &str) -> String {
    let a = &app.allow;
    let mut shared = vec!["ipc"];
    if a.network {
        shared.push("network");
    }
    let mut sockets = vec![];
    if a.wayland {
        sockets.push("wayland");
    }
    if a.audio {
        sockets.push("pulseaudio");
    }
    let mut devices: Vec<&str> = a.devices.iter().map(String::as_str).collect();
    if a.gpu {
        devices.push("dri");
    }
    let files: Vec<String> = a.files.iter().map(|f| f.replace(&e.home.display().to_string(), "~")).collect();
    format!(
        "[Application]\nname={}\nruntime=runtime/native/x86_64/1\n\n[Instance]\ninstance-id={}\napp-path={}\nbranch=native\narch=x86_64\nflatpak-version=1.18.0\nsession-bus-proxy=true\nsystem-bus-proxy={}\n\n[Context]\nshared={};\nsockets={};\ndevices={};\nfilesystems={};\n",
        app.id,
        instance,
        root(&app.name).join("usr").display(),
        !a.system_dbus.is_empty(),
        shared.join(";"),
        sockets.join(";"),
        devices.join(";"),
        files.join(";"),
    )
}

/// A bus proxy for the app, run inside a sandbox carrying the app's
/// /.flatpak-info so the portals know whose requests come through it.
fn bus_proxy(app: &App, e: &Env, dir: &Path, info: &Path, system: bool) -> Result<Option<(std::process::Child, PathBuf)>> {
    let (upstream, socket, rules) = if system {
        if app.allow.system_dbus.is_empty() {
            return Ok(None);
        }
        let rules: Vec<String> = app.allow.system_dbus.iter().map(|n| format!("--talk={n}")).collect();
        ("unix:path=/run/dbus/system_bus_socket".to_string(), dir.join("system-bus"), rules)
    } else {
        let upstream = std::env::var("DBUS_SESSION_BUS_ADDRESS").unwrap_or_else(|_| format!("unix:path={}/bus", e.runtime.display()));
        let mut rules = vec![
            format!("--own={}", app.id),
            format!("--own={}.*", app.id),
            "--talk=org.freedesktop.portal.*".into(),
            "--broadcast=org.freedesktop.portal.*=@/org/freedesktop/portal/*".into(),
        ];
        rules.extend(app.allow.dbus.iter().map(|n| format!("--talk={n}")));
        rules.extend(app.allow.dbus_own.iter().map(|n| format!("--own={n}")));
        (upstream, dir.join("bus"), rules)
    };
    let _ = std::fs::remove_file(&socket);
    let mut c = Command::new("bwrap");
    c.args(["--ro-bind", "/usr", "/usr", "--symlink", "usr/lib", "/lib", "--symlink", "usr/lib", "/lib64", "--symlink", "usr/bin", "/bin", "--ro-bind", "/etc", "/etc"]);
    c.arg("--ro-bind").arg(info).arg("/.flatpak-info");
    c.arg("--bind").arg(&e.runtime).arg(&e.runtime);
    if system {
        c.args(["--ro-bind", "/run/dbus", "/run/dbus"]);
    } else if let Some(path) = upstream.strip_prefix("unix:path=").map(|p| p.split(',').next().unwrap_or(p))
        && !Path::new(path).starts_with(&e.runtime)
    {
        // A session bus outside the runtime dir (/tmp/dbus-…, from dbus-launch).
        c.arg("--ro-bind").arg(path).arg(path);
    }
    c.args(["--die-with-parent", "--unshare-pid", "--", "xdg-dbus-proxy"]).arg(&upstream).arg(&socket).arg("--filter").args(&rules);
    let child = c.spawn().context("starting xdg-dbus-proxy")?;
    for _ in 0..200 {
        if socket.exists() {
            return Ok(Some((child, socket)));
        }
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    bail!("the bus proxy didn't start");
}

/// Start the app under bwrap and wait for it. `exec`: a program (and its
/// arguments) to start instead of its default command; `args` go after.
/// The GPU driver folder an app allowed the GPU gets, if one is set and there.
fn gpu_driver(app: &App, global: &App) -> Option<PathBuf> {
    if !app.allow.gpu {
        return None;
    }
    let dir = if app.gpu_driver.is_empty() { &global.gpu_driver } else { &app.gpu_driver };
    Some(PathBuf::from(dir)).filter(|d| !dir.is_empty() && d.is_dir())
}

/// Where the loaders look for the driver at /run/host/gpu, ahead of the root's own.
fn gpu_driver_env(host: &Path, ld_library_path: Option<&str>) -> Vec<(&'static str, String)> {
    let g = "/run/host/gpu";
    let mut ld = format!("{g}/lib:{g}/lib32");
    if let Some(old) = ld_library_path.filter(|p| !p.is_empty()) {
        ld = format!("{ld}:{old}");
    }
    let mut v = vec![
        ("LD_LIBRARY_PATH", ld),
        ("__EGL_VENDOR_LIBRARY_DIRS", format!("{g}/egl_vendor.d:/usr/share/glvnd/egl_vendor.d")),
        ("__EGL_EXTERNAL_PLATFORM_CONFIG_DIRS", format!("{g}/egl_external_platform.d:/usr/share/egl/egl_external_platform.d")),
        ("GBM_BACKENDS_PATH", format!("{g}/gbm")),
        ("VK_ADD_DRIVER_FILES", format!("{g}/vulkan/icd.d")),
    ];
    // An X program inside (through Xwayland) asks glvnd for the server's GLX vendor, which isn't this driver's.
    if host.join("lib/libGLX_nvidia.so.0").exists() {
        v.push(("__GLX_VENDOR_LIBRARY_NAME", "nvidia".into()));
    }
    v
}

pub fn run(app: &App, global: &App, exec: Option<&[String]>, args: &[String]) -> Result<i32> {
    let e = env()?;
    let r = root(&app.name);
    if !r.join("usr").is_dir() {
        bail!("{} isn't installed: sudo native sandbox {}", app.name, app.name);
    }
    let dir = e.runtime.join("native/apps").join(&app.name);
    std::fs::create_dir_all(&dir)?;
    std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700))?;
    let info = dir.join("flatpak-info");
    let instance = format!("native-{}-{}", app.name, std::process::id());
    std::fs::write(&info, flatpak_info(app, &e, &instance))?;
    let (passwd, group) = identity(&e);
    std::fs::write(dir.join("passwd"), passwd)?;
    std::fs::write(dir.join("group"), group)?;

    let data = app.data(&e.home);
    for sub in ["", "config", "data", "cache", ".local/state"] {
        std::fs::create_dir_all(data.join(sub))?;
    }
    for p in &app.allow.persistent {
        std::fs::create_dir_all(data.join(p))?;
    }

    let mut proxies = vec![];
    let session = bus_proxy(app, &e, &dir, &info, false)?;
    let system = bus_proxy(app, &e, &dir, &info, true)?;

    let a = &app.allow;
    // Where Flatpak keeps a running app's pid: the portals look it up there.
    let idir = e.runtime.join(".flatpak").join(&instance);
    std::fs::create_dir_all(&idir)?;
    let _ = std::fs::copy(&info, idir.join("info"));
    let pidfile = std::fs::File::create(idir.join("bwrapinfo.json"))?;
    // A copy without close-on-exec, so bwrap gets it.
    let fd = unsafe { libc::dup(std::os::fd::AsRawFd::as_raw_fd(&pidfile)) };
    if fd < 0 {
        bail!("dup: {}", std::io::Error::last_os_error());
    }
    let mut c = Command::new("bwrap");
    let s = |p: &Path| p.as_os_str().to_owned();
    c.arg("--info-fd").arg(fd.to_string());
    c.args(["--unshare-all", "--die-with-parent", "--new-session"]);
    if a.network {
        c.arg("--share-net");
    }
    c.arg("--ro-bind").arg(r.join("usr")).arg("/usr");
    c.args(["--symlink", "usr/bin", "/bin", "--symlink", "usr/bin", "/sbin", "--symlink", "usr/lib", "/lib", "--symlink", "usr/lib", "/lib64"]);
    if r.join("opt").is_dir() {
        c.arg("--ro-bind").arg(r.join("opt")).arg("/opt");
    }
    c.arg("--ro-bind").arg(r.join("etc")).arg("/etc");
    for f in ["resolv.conf", "hosts", "localtime", "machine-id"] {
        c.arg("--ro-bind-try").arg(Path::new("/etc").join(f)).arg(Path::new("/etc").join(f));
    }
    c.arg("--ro-bind").arg(dir.join("passwd")).arg("/etc/passwd");
    c.arg("--ro-bind").arg(dir.join("group")).arg("/etc/group");
    if !app.no_flatpak_info {
        c.arg("--ro-bind").arg(&info).arg("/.flatpak-info");
    }
    c.args(["--proc", "/proc", "--tmpfs", "/tmp", "--dir", "/var", "--tmpfs", "/var/tmp", "--symlink", "../run", "/var/run"]);
    if r.join("var/cache").is_dir() {
        c.arg("--ro-bind").arg(r.join("var/cache")).arg("/var/cache");
    }
    c.args(["--dir", "/var/lib/dbus", "--symlink", "/etc/machine-id", "/var/lib/dbus/machine-id"]);
    // Devices.
    if a.devices.iter().any(|d| d == "all") {
        c.args(["--dev-bind", "/dev", "/dev"]);
    } else {
        c.args(["--dev", "/dev"]);
        if a.gpu {
            c.args(["--dev-bind-try", "/dev/dri", "/dev/dri"]);
            for v in std::fs::read_dir("/dev").into_iter().flatten().flatten().map(|d| d.path()).filter(|p| p.file_name().is_some_and(|n| n.to_string_lossy().starts_with("nvidia"))) {
                c.arg("--dev-bind").arg(&v).arg(&v);
            }
        }
        if a.camera {
            for v in std::fs::read_dir("/dev").into_iter().flatten().flatten().map(|d| d.path()).filter(|p| p.file_name().is_some_and(|n| n.to_string_lossy().starts_with("video") || n.to_string_lossy().starts_with("media"))) {
                c.arg("--dev-bind").arg(&v).arg(&v);
            }
        }
        if a.devices.iter().any(|d| d == "input") {
            c.args(["--dev-bind-try", "/dev/input", "/dev/input", "--dev-bind-try", "/dev/uinput", "/dev/uinput"]);
            for v in std::fs::read_dir("/dev").into_iter().flatten().flatten().map(|d| d.path()).filter(|p| p.file_name().is_some_and(|n| n.to_string_lossy().starts_with("hidraw"))) {
                c.arg("--dev-bind").arg(&v).arg(&v);
            }
        }
    }
    for sys in ["/sys/block", "/sys/bus", "/sys/class", "/sys/dev", "/sys/devices"] {
        c.args(["--ro-bind-try", sys, sys]);
    }
    c.args(["--ro-bind-try", "/run/udev", "/run/udev"]);
    // The host's generated locales (an app's glibc has none of its own).
    c.args(["--ro-bind-try", "/usr/lib/locale", "/usr/lib/locale"]);
    // The host's look: fonts, icons, cursors, themes.
    c.args(["--ro-bind-try", "/usr/share/fonts", "/run/host/fonts", "--ro-bind-try", "/usr/share/icons", "/run/host/share/icons", "--ro-bind-try", "/usr/share/themes", "/run/host/share/themes"]);
    c.arg("--ro-bind-try").arg(e.home.join(".local/share/fonts")).arg("/run/host/user-fonts");
    // Home: only the app's data folder, plus what it's allowed.
    c.arg("--dir").arg(&e.home);
    let mut files: Vec<String> = global.allow.files.clone();
    files.extend(a.files.iter().cloned());
    let mut binds: Vec<(PathBuf, PathBuf, bool)> = vec![];
    for f in &files {
        let (path, ro) = match f.strip_suffix(":ro") {
            Some(p) => (p, true),
            None => (f.strip_suffix(":rw").unwrap_or(f), false),
        };
        match path {
            "home" => binds.push((e.home.clone(), e.home.clone(), ro)),
            "host" => {
                binds.push((e.home.clone(), e.home.clone(), ro));
                for m in ["/media", "/mnt", "/run/media"] {
                    binds.push((m.into(), m.into(), ro));
                }
            }
            p => {
                let p = expand(p, &e.home);
                binds.push((p.clone(), p, ro));
            }
        }
    }
    // The usual folders are the app's own, for apps that don't read the XDG
    // variables (ZoomLauncher reads ~/.config/zoomus.conf).
    for (from, to) in [("config", ".config"), ("data", ".local/share"), ("cache", ".cache")] {
        binds.push((data.join(from), e.home.join(to), false));
    }
    // Wider paths first, so a narrower one can go over them.
    binds.sort_by_key(|(_, to, _)| to.components().count());
    for (from, to, ro) in &binds {
        c.arg(if *ro { "--ro-bind-try" } else { "--bind-try" }).arg(from).arg(to);
    }
    c.arg("--bind").arg(&data).arg(&data);
    for p in &a.persistent {
        c.arg("--bind").arg(data.join(p)).arg(e.home.join(p));
    }
    // A private runtime directory with only the sockets it's allowed.
    c.args(["--perms", "0700"]).arg("--tmpfs").arg(&e.runtime);
    let wayland = std::env::var("WAYLAND_DISPLAY").unwrap_or_else(|_| "wayland-0".into());
    let wayland_path = if wayland.starts_with('/') { PathBuf::from(&wayland) } else { e.runtime.join(&wayland) };
    if a.wayland {
        c.arg("--ro-bind-try").arg(&wayland_path).arg(e.runtime.join("wayland-0"));
    }
    if a.audio {
        c.arg("--ro-bind-try").arg(e.runtime.join("pipewire-0")).arg(e.runtime.join("pipewire-0"));
        c.arg("--ro-bind-try").arg(e.runtime.join("pulse/native")).arg(e.runtime.join("pulse/native"));
    }
    if let Some((child, sock)) = session {
        c.arg("--ro-bind").arg(&sock).arg(e.runtime.join("bus"));
        proxies.push(child);
    }
    if let Some((child, sock)) = system {
        c.arg("--ro-bind").arg(&sock).arg("/run/dbus/system_bus_socket");
        proxies.push(child);
    }
    // Files the file chooser hands it.
    c.arg("--bind-try").arg(e.runtime.join("doc/by-app").join(&app.id)).arg(e.runtime.join("doc"));

    c.arg("--clearenv");
    let mut vars: BTreeMap<String, String> = BTreeMap::new();
    for k in ["LANG", "LANGUAGE", "LC_ALL", "LC_CTYPE", "LC_MESSAGES", "LC_TIME", "LC_NUMERIC", "LC_MONETARY", "LC_PAPER", "LC_MEASUREMENT", "TERM", "COLORTERM", "XCURSOR_THEME", "XCURSOR_SIZE", "XDG_CURRENT_DESKTOP", "XDG_SESSION_DESKTOP", "DESKTOP_SESSION", "TZ", "QT_SCALE_FACTOR", "GDK_SCALE", "GDK_DPI_SCALE"] {
        if let Ok(v) = std::env::var(k) {
            vars.insert(k.into(), v);
        }
    }
    let user = std::env::var("USER").unwrap_or_else(|_| "user".into());
    for (k, v) in [
        ("PATH", "/usr/local/bin:/usr/bin".to_string()),
        ("HOME", e.home.display().to_string()),
        ("USER", user.clone()),
        ("LOGNAME", user),
        ("XDG_RUNTIME_DIR", e.runtime.display().to_string()),
        ("XDG_SESSION_TYPE", "wayland".into()),
        ("WAYLAND_DISPLAY", "wayland-0".into()),
        ("DBUS_SESSION_BUS_ADDRESS", format!("unix:path={}/bus", e.runtime.display())),
        ("XDG_DATA_DIRS", "/usr/local/share:/usr/share:/run/host/share".into()),
        ("XDG_CONFIG_HOME", data.join("config").display().to_string()),
        ("XDG_DATA_HOME", data.join("data").display().to_string()),
        ("XDG_CACHE_HOME", data.join("cache").display().to_string()),
        ("XDG_STATE_HOME", data.join(".local/state").display().to_string()),
        ("XCURSOR_PATH", format!("/run/host/share/icons:{}/.icons", e.home.display())),
        // Wayland only: there's no X server to fall back to.
        ("GDK_BACKEND", "wayland".into()),
        // glycin (gdk-pixbuf's image loaders) sees /.flatpak-info and reaches for flatpak-spawn; the app is sandboxed already.
        ("GLYCIN_DISABLE_SANDBOX", "1".into()),
        ("QT_QPA_PLATFORM", "wayland".into()),
        ("SDL_VIDEODRIVER", "wayland".into()),
        ("MOZ_ENABLE_WAYLAND", "1".into()),
        ("ELECTRON_OZONE_PLATFORM_HINT", "wayland".into()),
        ("FLATPAK_ID", app.id.clone()),
        ("container", "native".into()),
    ] {
        vars.insert(k.into(), v);
    }
    for (k, v) in global.env.iter().chain(&app.env) {
        if v.is_empty() {
            vars.remove(k);
        } else {
            vars.insert(k.clone(), v.clone());
        }
    }
    if app.no_flatpak_info {
        vars.remove("FLATPAK_ID");
    }
    if let Some(gpu) = gpu_driver(app, global) {
        c.arg("--ro-bind").arg(&gpu).arg("/run/host/gpu");
        for (k, v) in gpu_driver_env(&gpu, vars.get("LD_LIBRARY_PATH").map(String::as_str)) {
            vars.insert(k.into(), v);
        }
    }
    for (k, v) in &vars {
        c.arg("--setenv").arg(k).arg(v);
    }
    c.arg("--chdir").arg(&e.home);
    let cmd: Vec<String> = match exec {
        Some(x) if !x.is_empty() => x.to_vec(),
        _ => default_command(app)?,
    };
    if cmd.is_empty() {
        bail!("{} has nothing to run", app.name);
    }
    c.arg("--").args(&app.wrap).args(&cmd).args(args.iter().map(|a| s(Path::new(a))));
    let status = c.status().context("starting bwrap");
    unsafe { libc::close(fd) };
    drop(pidfile);
    let _ = std::fs::remove_dir_all(&idir);
    let status = status?;
    for mut p in proxies {
        let _ = p.kill();
        let _ = p.wait();
    }
    Ok(status.code().unwrap_or(1))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn dirs() -> (tempfile_dir::Dir, tempfile_dir::Dir) {
        (tempfile_dir::Dir::new("defaults"), tempfile_dir::Dir::new("settings"))
    }

    mod tempfile_dir {
        pub struct Dir(pub std::path::PathBuf);
        impl Dir {
            pub fn new(what: &str) -> Dir {
                let p = std::env::temp_dir().join(format!("native-apps-{what}-{}-{:?}", std::process::id(), std::thread::current().id()));
                let _ = std::fs::remove_dir_all(&p);
                std::fs::create_dir_all(&p).unwrap();
                Dir(p)
            }
        }
        impl Drop for Dir {
            fn drop(&mut self) {
                let _ = std::fs::remove_dir_all(&self.0);
            }
        }
    }

    #[test]
    fn your_changes_go_over_the_defaults_and_only_they_are_saved() {
        let (d, s) = dirs();
        std::fs::write(d.0.join("zoom.toml"), "id = \"us.zoom.Zoom\"\n[allow]\nwayland = true\nnetwork = true\nfiles = [\"~/Downloads\"]\n").unwrap();
        let mut app = load_from("zoom", &d.0, &s.0).unwrap();
        assert_eq!((app.package.as_str(), app.id.as_str()), ("zoom", "us.zoom.Zoom"));
        set(&mut app, "network", None, false).unwrap();
        set(&mut app, "files", Some("~/Documents"), true).unwrap();
        save_to(&app, &d.0, &s.0).unwrap();
        let saved = std::fs::read_to_string(s.0.join("zoom.toml")).unwrap();
        assert!(saved.contains("network = false") && saved.contains("~/Documents") && !saved.contains("wayland"), "{saved}");
        let again = load_from("zoom", &d.0, &s.0).unwrap();
        assert_eq!(again, app);
        // Back to the defaults: nothing left to keep.
        set(&mut app, "network", None, true).unwrap();
        set(&mut app, "files", Some("~/Documents"), false).unwrap();
        save_to(&app, &d.0, &s.0).unwrap();
        assert!(!s.0.join("zoom.toml").exists());
    }

    #[test]
    fn an_unknown_app_gets_plain_settings() {
        let (d, s) = dirs();
        let app = load_from("foo", &d.0, &s.0).unwrap();
        assert_eq!(app.id, "native.foo");
        assert!(app.allow.wayland && app.allow.audio && app.allow.gpu && !app.allow.network);
    }

    #[test]
    fn same_files_are_stored_once() {
        let t = tempfile_dir::Dir::new("store");
        let store = t.0.join(".store");
        let (a, b) = (t.0.join("a"), t.0.join("b"));
        std::fs::write(&a, "same").unwrap();
        std::fs::write(&b, "same").unwrap();
        share(&store, &a).unwrap();
        share(&store, &b).unwrap();
        assert_eq!(a.metadata().unwrap().ino(), b.metadata().unwrap().ino());
        assert_eq!(a.metadata().unwrap().nlink(), 3);
        std::fs::remove_file(&a).unwrap();
        std::fs::remove_file(&b).unwrap();
        assert_eq!(prune_store_in(&store).0, 1);
    }

    #[test]
    fn the_gpu_driver_goes_to_apps_allowed_the_gpu_and_ahead_of_the_roots_libraries() {
        let dir = std::env::temp_dir().join(format!("native-gpu-{}", std::process::id()));
        std::fs::create_dir_all(dir.join("lib")).unwrap();
        let global = App { gpu_driver: dir.display().to_string(), ..App::default() };
        let mut app = App::default();
        assert_eq!(gpu_driver(&app, &global), None);
        app.allow.gpu = true;
        assert_eq!(gpu_driver(&app, &global), Some(dir.clone()));
        let env = gpu_driver_env(&dir, Some("/opt/app/lib"));
        assert!(env.contains(&("LD_LIBRARY_PATH", "/run/host/gpu/lib:/run/host/gpu/lib32:/opt/app/lib".into())));
        assert!(!env.iter().any(|(k, _)| *k == "__GLX_VENDOR_LIBRARY_NAME"));
        std::fs::write(dir.join("lib/libGLX_nvidia.so.0"), "").unwrap();
        assert!(gpu_driver_env(&dir, None).contains(&("__GLX_VENDOR_LIBRARY_NAME", "nvidia".into())));
        let gone = App { gpu_driver: dir.join("missing").display().to_string(), ..App::default() };
        assert_eq!(gpu_driver(&app, &gone), None);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn exec_lines_split_like_launchers() {
        assert_eq!(split_exec(r#"/opt/zoom/ZoomLauncher %U"#), ["/opt/zoom/ZoomLauncher", "%U"]);
        assert_eq!(split_exec(r#""/usr/bin/my app" --flag "a \"b\"""#), ["/usr/bin/my app", "--flag", "a \"b\""]);
    }
}
