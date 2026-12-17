//! /etc/native.toml. Every setting has a default; paths are inside `root`.

use anyhow::{Context, Result, bail};
use serde::Deserialize;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

/// The rules native ships for fitting Arch's and Artix's packages to this
/// system; native.toml adds to them.
pub const COMPAT: &str = "/usr/share/native/compat.toml";

/// One stand-in or several.
#[derive(Debug, Clone, Deserialize)]
#[serde(untagged)]
pub enum StandIn {
    One(String),
    Many(Vec<String>),
}

impl StandIn {
    pub fn names(&self) -> Vec<&str> {
        match self {
            StandIn::One(s) => vec![s.as_str()],
            StandIn::Many(v) => v.iter().map(|s| s.as_str()).collect(),
        }
    }
}

/// compat.toml: only the rules, no settings.
#[derive(Debug, Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
struct Compat {
    never: Vec<String>,
    stand_in: BTreeMap<String, StandIn>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Repo {
    pub name: String,
    /// Base URL holding <name>.db and the packages (http(s):// or file://).
    pub server: String,
    /// Only sandboxed apps install from it (forge's builds against the distro's
    /// libraries); the system never does.
    #[serde(default, rename = "sandboxed", alias = "apps")]
    pub apps: bool,
}

/// A distro repo reached through a pacman mirrorlist. Packages come from
/// here only when forge doesn't have them; forge adopts what you install.
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Upstream {
    pub name: String,
    /// Its mirrorlist. Default: its distro's, from `mirrorlists`.
    #[serde(default)]
    pub mirrorlist: PathBuf,
    /// Whose repo it is ("arch", "artix"), naming its mirrorlist.
    #[serde(default)]
    pub distro: Option<String>,
    /// Only forge's builds use it: native leaves it out.
    #[serde(default)]
    pub build_only: bool,
    /// Only sandboxed apps install from it, never the system.
    #[serde(default, rename = "sandboxed", alias = "apps")]
    pub apps: bool,
}

/// forge's upstream.toml: the distro repos it builds against.
#[derive(Debug, Default, Deserialize)]
#[serde(default)]
struct Published {
    upstream: Vec<PublishedRepo>,
}

#[derive(Debug, Deserialize)]
struct PublishedRepo {
    name: String,
    distro: Option<String>,
    server: Option<String>,
    #[serde(default)]
    build_only: bool,
    #[serde(default, rename = "sandboxed", alias = "apps")]
    apps: bool,
}

/// `[forge]`: what the forge command needs on a machine that sends its
/// builds to a server. native only checks the spelling.
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct ForgeClient {
    /// SSH target of the build server. Empty: forge runs here.
    pub server: String,
    /// How to run forge on the server.
    pub remote_command: Option<String>,
    /// Tell the server what's installed here after each transaction.
    pub track_installed: Option<bool>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Config {
    pub repos: Vec<Repo>,
    pub upstream: Vec<Upstream>,
    /// Take the upstream list from this repo (forge's upstream.toml, fetched
    /// by every refresh) in place of `upstream`, so this machine uses the
    /// distro repos forge builds against. Empty: `upstream` as written.
    pub upstream_from: String,
    /// Each distro's mirrorlist here, for repos named by distro.
    pub mirrorlists: BTreeMap<String, PathBuf>,
    /// The forge command's client settings (see ForgeClient).
    pub forge: ForgeClient,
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
    /// A config file both you and its package changed: put the package's
    /// changes into yours when they don't touch the same lines (yours before
    /// that stays as <file>.bak). Off, or on a conflict, yours stays as it is.
    pub merge_configs: bool,
    /// Packages that stay the distro's binaries (patterns, as in `skip`): an
    /// upstream repo's copy wins over forge's, and forge is never told you
    /// have them, so it doesn't adopt or build them.
    pub prebuilt: Vec<String>,
    /// Sandboxed apps (patterns, as in `skip`; `"*"` is all of them) whose
    /// roots install from forge alone, nothing from the distro's repos. One
    /// already sandboxed changes over when its root is made again.
    pub apps_from_forge: Vec<String>,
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
}

impl Default for Config {
    fn default() -> Self {
        Config {
            repos: vec![],
            upstream: vec![],
            upstream_from: String::new(),
            mirrorlists: BTreeMap::new(),
            forge: ForgeClient::default(),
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
            merge_configs: true,
            prebuilt: vec![],
            apps_from_forge: vec![],
            never: vec![],
            stand_in: BTreeMap::new(),
            services: ["/usr/lib/supervisor", "/etc/supervisor", "/etc/schedule-daemon"].map(PathBuf::from).to_vec(),
            downloads: 8,
            prefer: vec![],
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

    /// Does this sandboxed app's root take forge's builds only?
    pub fn app_from_forge(&self, app: &str) -> bool {
        !self.apps_from_forge.is_empty() && crate::hooks::patterns_match(&self.apps_from_forge, app)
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

    /// native.toml under `root`, on top of the shipped rules (COMPAT): its
    /// `never` patterns come after theirs (so a '!' takes one back out), and
    /// its stand-ins replace theirs of the same name.
    pub fn load_in(root: &Path, config: &Path) -> Result<Config> {
        let mut cfg = Config::load(&in_root(root, config))?;
        let path = in_root(root, Path::new(COMPAT));
        let compat: Compat = match std::fs::read_to_string(&path) {
            Ok(text) => toml::from_str(&text).with_context(|| format!("reading {}", path.display()))?,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Compat::default(),
            Err(e) => return Err(e).with_context(|| format!("reading {}", path.display())),
        };
        cfg.merge(compat);
        if let Some(list) = cfg.published_upstream(root)? {
            cfg.upstream = list;
        }
        let list = std::mem::take(&mut cfg.upstream);
        cfg.upstream = cfg.resolve(list)?;
        Ok(cfg)
    }

    /// Where the list `upstream_from` names is kept.
    pub fn upstream_file(&self, root: &Path) -> PathBuf {
        in_root(root, &self.repo_dir).join("upstream.toml")
    }

    /// The upstream list as `upstream_from`'s repo last published it, with
    /// mirrorlists filled in. None: not set, or not fetched yet.
    pub fn published_upstream(&self, root: &Path) -> Result<Option<Vec<Upstream>>> {
        if self.upstream_from.is_empty() {
            return Ok(None);
        }
        let path = self.upstream_file(root);
        let text = match std::fs::read_to_string(&path) {
            Ok(t) => t,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(e) => return Err(e).with_context(|| format!("reading {}", path.display())),
        };
        let p: Published = toml::from_str(&text).with_context(|| format!("reading {}", path.display()))?;
        let mut list = vec![];
        for r in p.upstream {
            if r.server.is_some() && r.distro.is_none() {
                bail!("{}'s repo list has {} at its own server; native only reaches distro repos through mirrorlists", self.upstream_from, r.name);
            }
            list.push(Upstream { name: r.name, mirrorlist: PathBuf::new(), distro: r.distro, build_only: r.build_only, apps: r.apps });
        }
        Ok(Some(self.resolve(list)?))
    }

    /// Leave out build-only repos and give each the mirrorlist of its distro.
    fn resolve(&self, list: Vec<Upstream>) -> Result<Vec<Upstream>> {
        let mut out = vec![];
        for mut u in list.into_iter().filter(|u| !u.build_only) {
            if u.mirrorlist.as_os_str().is_empty() {
                let Some(d) = &u.distro else { bail!("upstream repo {} has neither a mirrorlist nor a distro", u.name) };
                let Some(m) = self.mirrorlists.get(d) else {
                    bail!("upstream repo {} is {d}'s: add {d} = \"<its mirrorlist>\" under [mirrorlists] in native.toml", u.name)
                };
                u.mirrorlist = m.clone();
            }
            out.push(u);
        }
        Ok(out)
    }

    fn merge(&mut self, compat: Compat) {
        let mine = std::mem::take(&mut self.never);
        self.never = compat.never.into_iter().chain(mine).collect();
        for (k, v) in compat.stand_in {
            self.stand_in.entry(k).or_insert(v);
        }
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
    use super::*;

    #[test]
    fn reads_config() {
        let c: Config = toml::from_str("hold = [\"linux\"]\n[[repos]]\nname = \"forge\"\nserver = \"http://h:8081/forge\"\n").unwrap();
        assert_eq!(c.repos[0].name, "forge");
        assert_eq!(c.hold, ["linux"]);
        assert!(c.verify);
        assert_eq!(in_root(Path::new("/mnt"), Path::new("/var/lib/native")), Path::new("/mnt/var/lib/native"));
    }

    #[test]
    fn forges_repo_list_replaces_upstream() {
        let root = std::env::temp_dir().join(format!("native-upstream-{}", std::process::id()));
        let text = "upstream_from = \"forge\"\nrepo_dir = \"/repos\"\n[forge]\nserver = \"me@box\"\n[mirrorlists]\nartix = \"/m-artix\"\narch = \"/m-arch\"\n[[upstream]]\nname = \"old\"\nmirrorlist = \"/m\"\n";
        let c: Config = toml::from_str(text).unwrap();
        assert_eq!(c.forge.server, "me@box");
        assert!(c.published_upstream(&root).unwrap().is_none(), "nothing fetched yet: the list as written");
        std::fs::create_dir_all(root.join("repos")).unwrap();
        std::fs::write(
            root.join("repos/upstream.toml"),
            "[[upstream]]\nname = \"world\"\ndistro = \"artix\"\nsandboxed = true\n[[upstream]]\nname = \"core\"\ndistro = \"arch\"\nbuild_only = true\n[[upstream]]\nname = \"extra\"\ndistro = \"arch\"\n",
        )
        .unwrap();
        let list = c.published_upstream(&root).unwrap().unwrap();
        let got: Vec<(&str, &Path)> = list.iter().map(|u| (u.name.as_str(), u.mirrorlist.as_path())).collect();
        assert_eq!(got, [("world", Path::new("/m-artix")), ("extra", Path::new("/m-arch"))], "build-only repos left out");
        assert!(list[0].apps && !list[1].apps, "apps-only repos keep their flag");
        let c: Config = toml::from_str("upstream_from = \"forge\"\nrepo_dir = \"/repos\"\n").unwrap();
        assert!(c.published_upstream(&root).unwrap_err().to_string().contains("[mirrorlists]"));
        std::fs::remove_dir_all(&root).unwrap();
        assert!(toml::from_str::<Config>("[forge]\nsevrer = \"x\"\n").is_err(), "[forge] keys are checked");
    }

    fn compat() -> Config {
        let mut c: Config = toml::from_str("never = [\"!systemd-ukify\"]\n[stand_in]\nlibsystemd = \"mine\"\n").unwrap();
        c.merge(
            toml::from_str(
                "never = [\"*systemd*\", \"*-openrc\"]\n[stand_in]\nsystemd-libs = [\"libudev\", \"libelogind\"]\n\"libsystemd.so\" = \"libelogind.so\"\nlibsystemd = \"libelogind\"\ngone = []\n",
            )
            .unwrap(),
        );
        c
    }

    #[test]
    fn native_toml_adds_to_the_shipped_rules() {
        let c = compat();
        assert_eq!(c.never, ["*systemd*", "*-openrc", "!systemd-ukify"]);
        assert!(c.is_never("systemd") && c.is_never("lib32-systemd") && c.is_never("acpid-openrc"));
        assert!(!c.is_never("systemd-ukify"), "a '!' in native.toml takes a name back out");
        assert_eq!(c.stand_in["libsystemd"].names(), ["mine"], "native.toml's stand-in wins");
        assert!(toml::from_str::<Compat>("hold = [\"x\"]").is_err(), "compat.toml holds rules only");
    }

    #[test]
    fn the_shipped_rules_read() {
        let c: Compat = toml::from_str(include_str!("../../contrib/compat.toml")).unwrap();
        let mut cfg = Config::default();
        cfg.merge(c);
        assert!(cfg.is_never("systemd") && cfg.is_never("artix-archlinux-support") && cfg.is_never("cronie-dinit"));
        assert!(!cfg.is_never("libudev") && !cfg.is_never("s6"));
        let mut p = crate::pkginfo::Package { depends: vec!["systemd-libs".into(), "libsystemd.so=0-32".into()], ..Default::default() };
        cfg.adapt(&mut p);
        assert_eq!(p.depends, ["libudev", "libelogind", "libelogind.so=0-32"]);
    }

    #[test]
    fn stand_ins_replace_dependencies() {
        let c = compat();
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
