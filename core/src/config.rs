//! /etc/native.toml. Every setting has a default; paths are inside `root`.

use anyhow::{Context, Result};
use serde::Deserialize;
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Repo {
    pub name: String,
    /// Base URL holding <name>.db and the packages (http(s):// or file://).
    pub server: String,
    /// Only sandboxed apps install from it (forge's builds against the distro's
    /// libraries); the system never does.
    #[serde(default)]
    pub apps: bool,
}

/// A distro repo reached through a pacman mirrorlist. Packages come from
/// here only when forge doesn't have them; forge adopts what you install.
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Upstream {
    pub name: String,
    pub mirrorlist: PathBuf,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Config {
    pub repos: Vec<Repo>,
    pub upstream: Vec<Upstream>,
    /// Keys the upstream repos sign with (native-keyring installs it).
    pub upstream_keyring: PathBuf,
    /// Downloaded packages.
    pub cache_dir: PathBuf,
    /// Older versions of each package the cache keeps besides the installed
    /// one, trimmed after every transaction unless auto_clean = false. Undo
    /// and downgrade fetch what isn't here from forge, which keeps old builds.
    pub cache_keep: usize,
    pub auto_clean: bool,
    /// Transactions, install script and hook output, warnings. Empty: no log.
    pub log_file: PathBuf,
    /// Downloaded repo databases.
    pub repo_dir: PathBuf,
    /// gpgv keyring that package and database signatures are checked against.
    pub keyring: PathBuf,
    /// Check signatures. Only turned off for tests.
    pub verify: bool,
    /// Hook directories; a file in a later one replaces one of the same name.
    pub hook_dirs: Vec<PathBuf>,
    /// Never upgrade these.
    pub hold: Vec<String>,
    /// Never remove these without --force: the system doesn't run without them.
    pub protect: Vec<String>,
    /// Paths never written to disk (globs; a leading '!' brings a path back,
    /// the last matching pattern wins).
    pub skip: Vec<String>,
    /// Paths that stay yours once they exist: never replaced by an upgrade.
    /// The package's version goes to /usr/share/defaults.
    pub keep: Vec<String>,
    /// Packages that stay the distro's binaries (patterns, as in `skip`): an
    /// upstream repo's copy wins over forge's, and forge is never told you
    /// have them, so it doesn't adopt or build them.
    pub prebuilt: Vec<String>,
    /// Packages native acts as if no repo has (patterns, as in `skip`): never
    /// installed, on the system or in an app's root, even as a dependency.
    pub never: Vec<String>,
    /// Packages downloaded at once.
    pub downloads: usize,
    /// Show the AUR's packages in the browser (forge builds one before it's installed).
    pub aur: bool,
}

impl Default for Config {
    fn default() -> Self {
        Config {
            repos: vec![],
            upstream: vec![],
            upstream_keyring: "/etc/native/keys/upstream.gpg".into(),
            cache_dir: "/var/cache/native/pkg".into(),
            cache_keep: 0,
            auto_clean: true,
            log_file: "/var/log/native.log".into(),
            repo_dir: "/var/cache/native/repos".into(),
            keyring: "/etc/native/keys/forge.gpg".into(),
            verify: true,
            hook_dirs: ["/usr/share/libalpm/hooks", "/usr/share/native/hooks", "/etc/native/hooks"]
                .map(PathBuf::from)
                .to_vec(),
            hold: vec![],
            protect: ["glibc", "bash", "native", "init-sv"].map(String::from).to_vec(),
            skip: vec![],
            keep: vec![],
            prebuilt: vec![],
            never: vec![],
            downloads: 8,
            aur: true,
        }
    }
}

/// Names treated as prebuilt (.0) or not (.1) for this run, ahead of
/// native.toml: a change being tried, written down only once it went through.
/// NATIVE_PREBUILT (names, space-separated) starts .0 off.
static PREBUILT_TRY: std::sync::LazyLock<std::sync::Mutex<(Vec<String>, Vec<String>)>> = std::sync::LazyLock::new(|| {
    let add = std::env::var("NATIVE_PREBUILT").map(|v| v.split_whitespace().map(String::from).collect()).unwrap_or_default();
    std::sync::Mutex::new((add, vec![]))
});

pub fn prebuilt_try(add: &[String], drop: &[String]) {
    let mut o = PREBUILT_TRY.lock().unwrap();
    o.0.extend(add.iter().cloned());
    o.1.extend(drop.iter().cloned());
}

impl Config {
    pub fn is_prebuilt(&self, name: &str) -> bool {
        let o = PREBUILT_TRY.lock().unwrap();
        if o.1.iter().any(|n| n == name) {
            return false;
        }
        o.0.iter().any(|n| n == name) || (!self.prebuilt.is_empty() && crate::hooks::patterns_match(&self.prebuilt, name))
    }

    pub fn is_never(&self, name: &str) -> bool {
        !self.never.is_empty() && crate::hooks::patterns_match(&self.never, name)
    }

    pub fn is_upstream(&self, repo: &str) -> bool {
        self.upstream.iter().any(|u| u.name == repo)
    }

    /// A repo only sandboxed apps install from.
    pub fn is_apps(&self, repo: &str) -> bool {
        self.repos.iter().any(|r| r.name == repo && r.apps)
    }

    /// Read config text (as `load` reads the file).
    pub fn parse(text: &str) -> Result<Config> {
        Ok(toml::from_str(text)?)
    }

    /// `prebuilt = [...]` as a native.toml line.
    pub fn prebuilt_line(list: &[String]) -> String {
        format!("prebuilt = {}", toml::Value::Array(list.iter().map(|s| toml::Value::String(s.clone())).collect()))
    }

    pub fn load(path: &Path) -> Result<Config> {
        match std::fs::read_to_string(path) {
            Ok(text) => toml::from_str(&text).with_context(|| format!("reading {}", path.display())),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Config::default()),
            Err(e) => Err(e).with_context(|| format!("reading {}", path.display())),
        }
    }
}

/// `p` (an absolute path) inside `root`.
pub fn in_root(root: &Path, p: &Path) -> PathBuf {
    root.join(p.strip_prefix("/").unwrap_or(p))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_config() {
        let c: Config = toml::from_str("hold = [\"linux\"]\n[[repos]]\nname = \"forge\"\nserver = \"http://h:8081/forge\"\n").unwrap();
        assert_eq!(c.repos[0].name, "forge");
        assert_eq!(c.hold, ["linux"]);
        assert!(c.verify);
        assert_eq!(in_root(Path::new("/mnt"), Path::new("/var/lib/native")), Path::new("/mnt/var/lib/native"));
    }
}
