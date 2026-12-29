//! /etc/native.toml. Every setting has a default; paths are inside `root`.

use anyhow::{Context, Result};
use serde::Deserialize;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

/// One stand-in or several.
#[derive(Debug, Clone, Deserialize)]
#[serde(untagged)]
pub enum StandIn {
    One(String),
    Many(Vec<String>),
}

fn one_or_many<'de, D: serde::Deserializer<'de>>(d: D) -> Result<Vec<String>, D::Error> {
    Ok(match StandIn::deserialize(d)? {
        StandIn::One(s) if s.is_empty() => vec![],
        StandIn::One(s) => vec![s],
        StandIn::Many(v) => v.into_iter().filter(|s| !s.is_empty()).collect(),
    })
}

impl StandIn {
    pub fn names(&self) -> Vec<&str> {
        match self {
            StandIn::One(s) => vec![s.as_str()],
            StandIn::Many(v) => v.iter().map(|s| s.as_str()).collect(),
        }
    }
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Repo {
    pub name: String,
    /// Base URL holding <name>.db and the packages (http(s):// or file://).
    pub server: String,
}

/// `[buildbot]` (`[forge]` in older files): what the buildbot command needs
/// on a machine that sends its builds to a server. native only checks the spelling.
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct BuildbotClient {
    /// SSH target of the build server. Empty: buildbot runs here.
    pub server: String,
    /// How to run buildbot on the server.
    pub remote_command: Option<String>,
    /// Tell the server what's installed here after each transaction.
    pub track_installed: Option<bool>,
}

/// The build server's key: buildbot.gpg, or forge.gpg where that is what there is.
fn keyring() -> PathBuf {
    let new = Path::new("/etc/native/keys/buildbot.gpg");
    let old = Path::new("/etc/native/keys/forge.gpg");
    if !new.exists() && old.exists() { old.into() } else { new.into() }
}

/// Whether a repo is a build server's own: `buildbot`, `buildbot-<machine>`, or `forge` as it was named.
pub fn is_buildbot(repo: &str) -> bool {
    repo == "buildbot" || repo.starts_with("buildbot-") || repo == "forge" || repo.starts_with("forge-")
}

#[derive(Debug, Clone, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Config {
    pub repos: Vec<Repo>,
    /// The buildbot command's client settings (see BuildbotClient).
    #[serde(alias = "forge")]
    pub buildbot: BuildbotClient,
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
    /// A config file both you and its package changed: put the package's
    /// changes into yours when they don't touch the same lines (yours before
    /// that stays as <file>.bak). Off, or on a conflict, yours stays as it is.
    pub merge_configs: bool,
    /// Packages native acts as if no repo has (patterns, as in `skip`): never
    /// installed, on the system or in an app's root, even as a dependency.
    pub never: Vec<String>,
    /// Dependencies met by other packages here: a dependency on the key
    /// counts as one on each of its values (`"systemd-libs" = ["libudev",
    /// "libelogind"]`). A soname value (`libelogind.so`) keeps the version
    /// limit, which says the word size; a package name drops it, its versions
    /// being its own. An empty list drops the dependency.
    pub stand_in: BTreeMap<String, StandIn>,
    /// Where packages put the init's service files (and scheduled jobs). A
    /// package whose systemd unit runs a program none of its service files
    /// does isn't installed. Empty: no check.
    pub services: Vec<PathBuf>,
    /// Packages downloaded at once.
    pub downloads: usize,
    /// Which package to take when several provide a dependency and none is
    /// installed (`prefer = ["rust"]` over rustup for cargo).
    pub prefer: Vec<String>,
    /// Lists of build files (a tree's index.toml), one or several, read at
    /// each refresh: `native search` shows what's in them that no repo has,
    /// and `native install` asks the build server for one. Where two list a
    /// name, the first wins. Empty, the default: none. native-install writes
    /// the official tree's, and the hub's submissions commented out.
    #[serde(deserialize_with = "one_or_many")]
    pub tree_index: Vec<String>,
}

impl Default for Config {
    fn default() -> Self {
        Config {
            repos: vec![],
            buildbot: BuildbotClient::default(),
            cache_dir: "/var/cache/native/pkg".into(),
            cache_keep: 0,
            auto_clean: true,
            log_file: "/var/log/native.log".into(),
            repo_dir: "/var/cache/native/repos".into(),
            keyring: keyring(),
            verify: true,
            hook_dirs: ["/usr/share/libalpm/hooks", "/usr/share/native/hooks", "/etc/native/hooks"]
                .map(PathBuf::from)
                .to_vec(),
            hold: vec![],
            protect: ["glibc", "bash", "native", "init-sv"].map(String::from).to_vec(),
            skip: vec![],
            keep: vec![],
            merge_configs: true,
            never: vec![],
            stand_in: BTreeMap::new(),
            services: ["/usr/lib/supervisor", "/etc/supervisor", "/etc/schedule-daemon"].map(PathBuf::from).to_vec(),
            downloads: 8,
            prefer: vec![],
            tree_index: vec![],
        }
    }
}

impl Config {
    pub fn is_never(&self, name: &str) -> bool {
        !self.never.is_empty() && crate::hooks::patterns_match(&self.never, name)
    }

    /// native.toml under `root`.
    pub fn load_in(root: &Path, config: &Path) -> Result<Config> {
        Config::load(&in_root(root, config))
    }

    /// A package's dependencies as this system meets them: stand-ins put in
    /// (see `stand_in`), and optional dependencies on what `never` keeps out
    /// left off. A dependency on a `never` package with no stand-in stays, so
    /// planning stops and says why.
    pub fn adapt(&self, p: &mut crate::pkginfo::Package) {
        if self.stand_in.is_empty() && self.never.is_empty() {
            return;
        }
        let mut deps: Vec<String> = vec![];
        for d in std::mem::take(&mut p.depends) {
            for n in self.stand_ins(&d) {
                if !deps.contains(&n) {
                    deps.push(n);
                }
            }
        }
        p.depends = deps;
        let mut opt: Vec<String> = vec![];
        for o in std::mem::take(&mut p.optdepends) {
            let (dep, why) = match o.split_once(": ") {
                Some((d, w)) => (d, Some(w)),
                None => (o.as_str(), None),
            };
            for n in self.stand_ins(dep) {
                if self.is_never(crate::pkginfo::dep_name(&n)) {
                    continue;
                }
                let line = match why {
                    Some(w) => format!("{n}: {w}"),
                    None => n,
                };
                let name = |x: &str| crate::pkginfo::dep_name(x.split(": ").next().unwrap_or(x)).to_string();
                if !opt.iter().any(|x| name(x) == name(&line)) {
                    opt.push(line);
                }
            }
        }
        p.optdepends = opt;
    }

    /// What one dependency becomes under `stand_in`.
    fn stand_ins(&self, dep: &str) -> Vec<String> {
        let d = crate::pkginfo::parse_dep(dep);
        let Some(s) = self.stand_in.get(d.name) else { return vec![dep.to_string()] };
        s.names()
            .into_iter()
            .map(|n| match (d.op, d.version) {
                (Some(op), Some(v)) if n.contains(".so") && crate::pkginfo::parse_dep(n).op.is_none() => format!("{n}{op}{v}"),
                _ => n.to_string(),
            })
            .collect()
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
    #[test]
    fn tree_index_one_or_several() {
        let c: Config = toml::from_str("tree_index = \"https://a/index.toml\"").unwrap();
        assert_eq!(c.tree_index, ["https://a/index.toml"]);
        let c: Config = toml::from_str("tree_index = [\"https://a/index.toml\", \"\", \"https://b/index.toml\"]").unwrap();
        assert_eq!(c.tree_index, ["https://a/index.toml", "https://b/index.toml"]);
        let c: Config = toml::from_str("tree_index = \"\"").unwrap();
        assert!(c.tree_index.is_empty());
        assert!(toml::from_str::<Config>("").unwrap().tree_index.is_empty());
    }

    use super::*;

    #[test]
    fn reads_config() {
        let c: Config = toml::from_str("hold = [\"linux\"]\n[[repos]]\nname = \"forge\"\nserver = \"http://h:8081/forge\"\n").unwrap();
        assert_eq!(c.repos[0].name, "forge");
        assert_eq!(c.hold, ["linux"]);
        assert!(c.verify);
        assert_eq!(in_root(Path::new("/mnt"), Path::new("/var/lib/native")), Path::new("/mnt/var/lib/native"));
    }

    fn rules() -> Config {
        toml::from_str(
            "never = [\"*systemd*\", \"*-openrc\", \"!systemd-ukify\"]\n[stand_in]\nsystemd-libs = [\"libudev\", \"libelogind\"]\n\"libsystemd.so\" = \"libelogind.so\"\nlibsystemd = \"libelogind\"\ngone = []\n",
        )
        .unwrap()
    }

    #[test]
    fn never_patterns_match() {
        let c = rules();
        assert!(c.is_never("systemd") && c.is_never("lib32-systemd") && c.is_never("acpid-openrc"));
        assert!(!c.is_never("systemd-ukify"), "a '!' takes a name back out");
        assert!(!c.is_never("libudev"));
        assert!(toml::from_str::<Config>("[forge]\nsevrer = \"x\"\n").is_err(), "[forge] keys are checked");
        assert_eq!(toml::from_str::<Config>("[forge]\nserver = \"x\"\n").unwrap().buildbot.server, "x");
        assert_eq!(toml::from_str::<Config>("[buildbot]\nserver = \"y\"\n").unwrap().buildbot.server, "y");
        assert!(is_buildbot("buildbot-unix") && is_buildbot("forge") && !is_buildbot("local"));
    }

    #[test]
    fn stand_ins_replace_dependencies() {
        let c = rules();
        let mut p = crate::pkginfo::Package {
            depends: vec!["glibc".into(), "systemd-libs>=255".into(), "libsystemd.so=0-64".into(), "systemd".into(), "libudev".into(), "gone>=1".into()],
            optdepends: vec!["systemd-libs: journal output".into(), "python-systemd: journal".into(), "acpid-openrc".into(), "curl: downloads".into()],
            ..Default::default()
        };
        c.adapt(&mut p);
        // A package name's version limit goes; a soname's stays (it says 32 or 64 bits).
        assert_eq!(p.depends, ["glibc", "libudev", "libelogind", "libelogind.so=0-64", "systemd"]);
        assert_eq!(p.optdepends, ["libudev: journal output", "libelogind: journal output", "curl: downloads"]);
    }
}
