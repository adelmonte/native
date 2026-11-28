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
    /// Keys the upstream repos sign with: pacman's keyring.
    pub upstream_keyring: PathBuf,
    /// Downloaded packages.
    pub cache_dir: PathBuf,
    /// Downloaded repo databases.
    pub repo_dir: PathBuf,
    /// gpgv keyring that package and database signatures are checked against.
    pub keyring: PathBuf,
    /// Check signatures. Only turned off for tests.
    pub verify: bool,
    /// Hook directories; a file in a later one replaces one of the same name.
    pub hook_dirs: Vec<PathBuf>,
    /// Also keep pacman's local database up to date, so pacman and anything
    /// that reads its database keep working.
    pub pacman_compat: bool,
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
            upstream_keyring: "/etc/pacman.d/gnupg/pubring.gpg".into(),
            cache_dir: "/var/cache/native/pkg".into(),
            repo_dir: "/var/cache/native/repos".into(),
            keyring: "/etc/native/keys/forge.gpg".into(),
            verify: true,
            hook_dirs: ["/usr/share/libalpm/hooks", "/usr/share/native/hooks", "/etc/pacman.d/hooks", "/etc/native/hooks"]
                .map(PathBuf::from)
                .to_vec(),
            pacman_compat: true,
            hold: vec![],
            protect: ["glibc", "bash", "native", "init-sv"].map(String::from).to_vec(),
            skip: vec![],
            keep: vec![],
            downloads: 8,
            aur: true,
        }
    }
}

impl Config {
    pub fn is_upstream(&self, repo: &str) -> bool {
        self.upstream.iter().any(|u| u.name == repo)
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
