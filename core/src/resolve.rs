//! Turning a request (install these, remove those, update everything) into a
//! plan: which packages to install, upgrade and remove, in what order, with
//! every dependency met and no conflicts left. Nothing here touches the system.

use crate::graph::Graph;
use crate::pkginfo::{Package, parse_dep};
use crate::syncdb::SyncPkg;
use crate::version::vercmp;
use anyhow::{Result, bail};
use std::collections::{BTreeMap, BTreeSet};


#[derive(Debug, Clone, PartialEq)]
pub enum Why {
    Requested,
    /// Needed by this package.
    Dependency(String),
    Upgrade,
    /// Same version, rebuilt by forge.
    Rebuild,
    /// Takes the place of these installed packages.
    Replaces(Vec<String>),
}

#[derive(Debug, Clone)]
pub struct Install {
    pub sp: SyncPkg,
    pub explicit: bool,
    /// The installed version this replaces, for upgrades and rebuilds.
    pub old: Option<String>,
    pub why: Why,
}

#[derive(Debug, Clone)]
pub struct Remove {
    pub name: String,
    pub version: String,
    pub why: String,
}

#[derive(Debug, Default)]
pub struct Plan {
    /// In dependency order: dependencies before the packages that need them.
    pub install: Vec<Install>,
    pub remove: Vec<Remove>,
    /// Things worth saying that aren't part of the plan.
    pub notes: Vec<String>,
    /// Removed packages' config files go too, even ones you changed
    /// (otherwise those are kept as .saved).
    pub purge: bool,
}

/// How `remove` goes about it.
#[derive(Debug, Default, Clone, Copy)]
pub struct RemoveHow {
    /// -c: also remove what depends on them.
    pub cascade: bool,
    /// -n: delete their config files, changed or not.
    pub purge: bool,
    /// Plain -R: leave the dependencies only they needed.
    pub keep_deps: bool,
    /// -dd: remove them even though other packages need them.
    pub nodeps: bool,
    /// Allow removing protected packages.
    pub force: bool,
}

impl Plan {
    pub fn is_empty(&self) -> bool {
        self.install.is_empty() && self.remove.is_empty()
    }
}

/// pacman's escape hatches for dependencies, set once by the command before
/// planning: `nodeps` 1 ignores version limits (-d), 2 ignores dependencies
/// altogether (-dd); `assume` are packages taken as installed (--assume-installed).
#[derive(Debug, Default)]
pub struct Relax {
    pub nodeps: u8,
    pub assume: Vec<Package>,
}

static RELAX: std::sync::OnceLock<Relax> = std::sync::OnceLock::new();

pub fn relax(r: Relax) {
    let _ = RELAX.set(r);
}

static PREFER: std::sync::Mutex<Vec<String>> = std::sync::Mutex::new(Vec::new());

/// Names to choose when several packages provide a dependency and none is
/// installed, earlier names first: an app's root takes the system's choices.
pub fn prefer(names: impl IntoIterator<Item = String>) {
    *PREFER.lock().unwrap() = names.into_iter().collect();
}

fn relaxed() -> &'static Relax {
    static NONE: Relax = Relax { nodeps: 0, assume: vec![] };
    RELAX.get().unwrap_or(&NONE)
}

/// A dependency as the escape hatches let it count; None: don't check it.
fn effective(dep: &str) -> Option<crate::pkginfo::Dep<'_>> {
    let mut d = parse_dep(dep);
    match relaxed().nodeps {
        0 => {}
        1 => {
            d.op = None;
            d.version = None;
        }
        _ => return None,
    }
    Some(d)
}

/// `name=version` (or a bare name) given to --assume-installed.
pub fn assumed(spec: &str) -> Package {
    let (name, version) = spec.split_once('=').unwrap_or((spec, ""));
    Package { name: name.to_string(), version: version.to_string(), ..Default::default() }
}

struct Ctx<'a> {
    installed: BTreeMap<&'a str, &'a Package>,
    /// The first repo offering a name wins (repos are in priority order).
    repo: BTreeMap<&'a str, &'a SyncPkg>,
    repo_list: &'a [SyncPkg],
}

impl<'a> Ctx<'a> {
    fn new(installed: &'a [Package], repo: &'a [SyncPkg]) -> Ctx<'a> {
        let mut by_name = BTreeMap::new();
        for sp in repo {
            by_name.entry(sp.pkg.name.as_str()).or_insert(sp);
        }
        Ctx { installed: installed.iter().map(|p| (p.name.as_str(), p)).collect(), repo: by_name, repo_list: repo }
    }

    /// The repo package for a dependency: the one with that exact name if it
    /// fits, else the only package providing it.
    fn provider(&self, dep: &str) -> Result<Option<&'a SyncPkg>> {
        let d = parse_dep(dep);
        if let Some(sp) = self.repo.get(d.name)
            && d.satisfied_by(&sp.pkg)
        {
            return Ok(Some(sp));
        }
        // Each name once, as the repo that wins for it has it, in priority order.
        let mut found: Vec<&SyncPkg> = vec![];
        for sp in self.repo_list.iter().filter(|sp| d.satisfied_by(&sp.pkg)) {
            if std::ptr::eq(self.repo[sp.pkg.name.as_str()], sp) && !found.iter().any(|f| f.pkg.name == sp.pkg.name) {
                found.push(sp);
            }
        }
        // One you have already, else the ones from the first repo that has any.
        if let Some(sp) = found.iter().find(|sp| self.installed.contains_key(sp.pkg.name.as_str())) {
            return Ok(Some(sp));
        }
        let rank = |sp: &&&SyncPkg| PREFER.lock().unwrap().iter().position(|n| *n == sp.pkg.name);
        if let Some(sp) = found.iter().filter(|sp| rank(sp).is_some()).min_by_key(|sp| rank(sp)) {
            return Ok(Some(sp));
        }
        if let Some(first) = found.first().map(|f| f.repo.clone()) {
            found.retain(|f| f.repo == first);
        }
        match found.len() {
            0 => Ok(None),
            1 => Ok(Some(found[0])),
            _ => {
                let names: Vec<&str> = found.iter().map(|sp| sp.pkg.name.as_str()).collect();
                bail!("several packages provide {dep}: {}; install the one you want by name", names.join(", "))
            }
        }
    }
}

/// Install `targets` (names, or names something provides), with their dependencies.
pub fn install(installed: &[Package], repo: &[SyncPkg], targets: &[String]) -> Result<Plan> {
    let ctx = Ctx::new(installed, repo);
    let mut plan = Plan::default();
    // Names first, then what only something provides: a name asked for that
    // also provides it (jack2 for jack) wins over picking a provider apart.
    let named = |t: &&String| ctx.repo.get(parse_dep(t).name).is_some_and(|sp| parse_dep(t).satisfied_by(&sp.pkg));
    let (first, rest): (Vec<&String>, Vec<&String>) = targets.iter().partition(named);
    for t in first.into_iter().chain(rest) {
        if !named(&t) && plan.install.iter().any(|i| parse_dep(t).satisfied_by(&i.sp.pkg)) {
            continue;
        }
        let Some(sp) = ctx.provider(t)? else { bail!("no repo has {t}") };
        if plan.install.iter().any(|i| i.sp.pkg.name == sp.pkg.name) {
            continue;
        }
        let old = ctx.installed.get(sp.pkg.name.as_str()).map(|p| p.version.clone());
        // Installing by name never goes backwards; a package file does what it's told.
        if let Some(o) = &old
            && sp.repo != "local"
            && vercmp(&sp.pkg.version, o).is_lt()
        {
            plan.notes.push(format!("{} {o} is newer than the repo's {}; kept (`native downgrade` goes back on purpose)", sp.pkg.name, sp.pkg.version));
            continue;
        }
        plan.install.push(Install { sp: sp.clone(), explicit: true, old, why: Why::Requested });
    }
    complete(&ctx, plan)
}

/// Upgrade everything that has a newer version, swap in same-version rebuilds,
/// and take packages that replace installed ones.
pub fn update(installed: &[Package], repo: &[SyncPkg], hold: &[String]) -> Result<Plan> {
    update_with(installed, repo, hold, false)
}

/// `update`; with `downgrade`, also go back to a repo's older version (pacman -Suu),
/// as when forge rolls a package back. Without it, those are only reported.
pub fn update_with(installed: &[Package], repo: &[SyncPkg], hold: &[String], downgrade: bool) -> Result<Plan> {
    let ctx = Ctx::new(installed, repo);
    let mut plan = Plan::default();
    for p in installed {
        if hold.contains(&p.name) {
            continue;
        }
        let Some(sp) = ctx.repo.get(p.name.as_str()) else { continue };
        let why = match vercmp(&sp.pkg.version, &p.version) {
            std::cmp::Ordering::Greater => Why::Upgrade,
            // forge rebuilt it at the same version: take the new build.
            std::cmp::Ordering::Equal if sp.pkg.build_date != 0 && sp.pkg.build_date != p.build_date => Why::Rebuild,
            // Imported from pacman: the repo's build takes over, whatever its version.
            std::cmp::Ordering::Less if downgrade || p.repo == crate::pacman::IMPORTED => Why::Upgrade,
            std::cmp::Ordering::Equal if p.repo == crate::pacman::IMPORTED => Why::Rebuild,
            std::cmp::Ordering::Less => {
                plan.notes.push(format!("{}: installed {} > {} {} (`update --downgrade` reverts)", p.name, p.version, sp.repo, sp.pkg.version));
                continue;
            }
            _ => continue,
        };
        plan.install.push(Install { sp: (*sp).clone(), explicit: p.explicit, old: Some(p.version.clone()), why });
    }
    for sp in repo {
        if ctx.installed.contains_key(sp.pkg.name.as_str()) || plan.install.iter().any(|i| i.sp.pkg.name == sp.pkg.name) {
            continue;
        }
        let replaced: Vec<&Package> = sp
            .pkg
            .replaces
            .iter()
            .flat_map(|r| {
                // By name only, as in pacman: replacing whatever merely
                // provides the name would take out unrelated packages.
                let d = parse_dep(r);
                ctx.installed.values().filter(move |p| p.name == d.name && d.allows(&p.version)).copied()
            })
            .filter(|p| !hold.contains(&p.name))
            .collect();
        if replaced.is_empty() {
            continue;
        }
        let names: Vec<String> = replaced.iter().map(|p| p.name.clone()).collect();
        for p in &replaced {
            plan.remove.push(Remove { name: p.name.clone(), version: p.version.clone(), why: format!("replaced by {}", sp.pkg.name) });
        }
        plan.install.push(Install { sp: sp.clone(), explicit: replaced.iter().any(|p| p.explicit), old: None, why: Why::Replaces(names) });
    }
    let plan = complete(&ctx, plan)?;
    // A held package stays put even when another upgrade needs a newer one:
    // stop and say so, rather than upgrading it behind the hold.
    let forced: Vec<String> = plan
        .install
        .iter()
        .filter(|i| hold.contains(&i.sp.pkg.name) && i.old.as_deref().is_some_and(|o| o != i.sp.pkg.version))
        .map(|i| match &i.why {
            Why::Dependency(by) => format!("{} (held; {by} needs {})", i.sp.pkg.name, i.sp.pkg.version),
            _ => format!("{} (held)", i.sp.pkg.name),
        })
        .collect();
    if !forced.is_empty() {
        bail!("the update would change held packages: {}. Unhold them, or `--ignore` what needs them", forced.join(", "));
    }
    Ok(plan)
}

/// Put exact packages back (older versions, usually from the cache) and
/// remove others: what undo and downgrade do. Still completed and checked
/// like any plan.
pub fn revert(installed: &[Package], repo: &[SyncPkg], installs: Vec<(SyncPkg, bool)>, removes: &[String]) -> Result<Plan> {
    let ctx = Ctx::new(installed, repo);
    let mut plan = Plan::default();
    for name in removes {
        if let Some(p) = ctx.installed.get(name.as_str()) {
            plan.remove.push(Remove { name: p.name.clone(), version: p.version.clone(), why: "undo".into() });
        }
    }
    for (sp, explicit) in installs {
        let old = ctx.installed.get(sp.pkg.name.as_str()).map(|p| p.version.clone());
        plan.install.push(Install { sp, explicit, old, why: Why::Requested });
    }
    complete(&ctx, plan)
}

/// Remove `targets` and the dependencies only they needed. With `cascade`,
/// also remove what depends on the targets.
pub fn remove(installed: &[Package], targets: &[String], how: RemoveHow, protect: &[String]) -> Result<Plan> {
    let RemoveHow { cascade, force, .. } = how;
    if cascade && how.nodeps {
        bail!("--cascade removes what needs them, --nodeps leaves it: pick one");
    }
    let g = Graph::new(installed);
    let mut set: BTreeSet<&str> = BTreeSet::new();
    for t in targets {
        let Some(p) = g.get(t) else { bail!("{t} is not installed") };
        if protect.contains(&p.name) && !force {
            bail!("{t} is needed to run the system; use --force if you really mean it");
        }
        set.insert(&p.name);
    }
    // Needs something only packages of `set` provide: with another
    // installed provider (a second portal backend) it loses nothing.
    let breaks = |u: &str, set: &BTreeSet<&str>| {
        g.get(u).is_some_and(|p| p.depends.iter().any(|d| {
            let by = g.resolve(d);
            !by.is_empty() && by.iter().all(|q| set.contains(q))
        }))
    };
    if cascade {
        let mut more = true;
        while more {
            let add: Vec<&str> = set.iter().flat_map(|n| g.needed_by(n)).filter(|n| !set.contains(n) && breaks(n, &set)).collect();
            more = !add.is_empty();
            set.extend(add);
        }
    } else if !how.nodeps {
        for t in &set {
            let users: Vec<&str> = g.needed_by(t).into_iter().filter(|u| !set.contains(u) && breaks(u, &set)).collect();
            if !users.is_empty() {
                bail!("{t} is needed by {}; remove those too, or use --cascade", users.join(", "));
            }
        }
    }
    // Dependencies that only the removed packages needed go too.
    if !how.keep_deps {
        loop {
            let add: Vec<&str> = installed
                .iter()
                .filter(|p| !p.explicit && !set.contains(p.name.as_str()))
                .filter(|p| {
                    let users = g.needed_by(&p.name);
                    !users.is_empty() && users.iter().all(|u| set.contains(u))
                })
                .map(|p| p.name.as_str())
                .collect();
            if add.is_empty() {
                break;
            }
            set.extend(add);
        }
    }
    let requested: BTreeSet<&str> = targets.iter().map(String::as_str).collect();
    let mut notes = vec![];
    if how.purge {
        notes.push("config files go too, including ones you changed".into());
    }
    if how.nodeps {
        notes.push("packages that need these are left without them".into());
    }
    let plan = Plan {
        install: vec![],
        notes,
        purge: how.purge,
        remove: set
            .iter()
            .map(|n| {
                let p = g.get(n).unwrap();
                let why = if requested.contains(n) { "requested".into() } else if cascade && !p.explicit { "no longer needed".into() } else if cascade { "depends on a removed package".into() } else { "no longer needed".into() };
                Remove { name: p.name.clone(), version: p.version.clone(), why }
            })
            .collect(),
    };
    if !how.nodeps {
        check(&Ctx::new(installed, &[]), &plan)?;
    }
    Ok(plan)
}

/// The packages the system would have after the plan.
fn world<'a>(ctx: &Ctx<'a>, plan: &'a Plan) -> Vec<&'a Package> {
    let gone: BTreeSet<&str> = plan.remove.iter().map(|r| r.name.as_str()).chain(plan.install.iter().map(|i| i.sp.pkg.name.as_str())).collect();
    ctx.installed
        .values()
        .filter(|p| !gone.contains(p.name.as_str()))
        .copied()
        .chain(plan.install.iter().map(|i| &i.sp.pkg))
        .chain(relaxed().assume.iter())
        .collect()
}

/// The world by every name a package answers to (its own and what it
/// provides), keeping the world's order: the only packages that can satisfy
/// a dependency on that name.
fn by_name<'a>(w: &[&'a Package]) -> std::collections::HashMap<&'a str, Vec<&'a Package>> {
    let mut by: std::collections::HashMap<&'a str, Vec<&'a Package>> = std::collections::HashMap::new();
    for &p in w {
        for n in std::iter::once(p.name.as_str()).chain(p.provides.iter().map(|x| parse_dep(x).name)) {
            let v = by.entry(n).or_default();
            if !v.last().is_some_and(|q| std::ptr::eq(*q, p)) {
                v.push(p);
            }
        }
    }
    by
}

fn candidates<'a, 'b>(by: &'b std::collections::HashMap<&'a str, Vec<&'a Package>>, name: &str) -> &'b [&'a Package] {
    by.get(name).map(|v| v.as_slice()).unwrap_or(&[])
}

/// Add missing dependencies and conflict removals until the plan is complete,
/// then check it and put the installs in order.
fn complete(ctx: &Ctx, mut plan: Plan) -> Result<Plan> {
    loop {
        let mut add: Vec<Install> = vec![];
        let mut drop: Vec<Remove> = vec![];
        {
            let w = world(ctx, &plan);
            let by = by_name(&w);
            for i in &plan.install {
                for dep in &i.sp.pkg.depends {
                    let Some(d) = effective(dep) else { continue };
                    if candidates(&by, d.name).iter().any(|p| d.satisfied_by(p)) || add.iter().any(|a| d.satisfied_by(&a.sp.pkg)) {
                        continue;
                    }
                    let Some(sp) = ctx.provider(dep)? else { bail!("{} needs {dep}, which no repo has", i.sp.pkg.name) };
                    let old = ctx.installed.get(sp.pkg.name.as_str()).map(|p| p.version.clone());
                    let explicit = ctx.installed.get(sp.pkg.name.as_str()).is_some_and(|p| p.explicit);
                    add.push(Install { sp: sp.clone(), explicit, old, why: Why::Dependency(i.sp.pkg.name.clone()) });
                }
            }
            // An installed package that stays but conflicts with a new one goes
            // only if the new one says it takes its place.
            for i in &plan.install {
                let new = &i.sp.pkg;
                for p in &w {
                    if p.name == new.name || !ctx.installed.contains_key(p.name.as_str()) || plan.install.iter().any(|j| j.sp.pkg.name == p.name) {
                        continue;
                    }
                    let clash = new.conflicts.iter().any(|c| parse_dep(c).satisfied_by(p)) || p.conflicts.iter().any(|c| parse_dep(c).satisfied_by(new));
                    if !clash {
                        continue;
                    }
                    let takes_place = new.replaces.iter().chain(new.provides.iter()).any(|r| parse_dep(r).name == p.name);
                    if !takes_place {
                        bail!("{} conflicts with installed {}; remove {} first", new.name, p.name, p.name);
                    }
                    if !drop.iter().any(|r| r.name == p.name) {
                        drop.push(Remove { name: p.name.clone(), version: p.version.clone(), why: format!("replaced by {}", new.name) });
                    }
                }
            }
        }
        if add.is_empty() && drop.is_empty() {
            break;
        }
        for a in add {
            if !plan.install.iter().any(|i| i.sp.pkg.name == a.sp.pkg.name) {
                plan.install.push(a);
            }
        }
        plan.remove.extend(drop);
    }
    check(ctx, &plan)?;
    plan.install = order(plan.install);
    Ok(plan)
}

/// Every package left after the plan has its dependencies, and no two conflict.
fn check(ctx: &Ctx, plan: &Plan) -> Result<()> {
    let w = world(ctx, plan);
    let by = by_name(&w);
    let mut problems = vec![];
    for p in &w {
        for dep in &p.depends {
            let Some(d) = effective(dep) else { continue };
            if !candidates(&by, d.name).iter().any(|q| d.satisfied_by(q)) {
                problems.push(format!("{} needs {dep}", p.name));
            }
        }
        for c in &p.conflicts {
            let d = parse_dep(c);
            if let Some(q) = candidates(&by, d.name).iter().find(|q| q.name != p.name && d.satisfied_by(q)) {
                problems.push(format!("{} conflicts with {}", p.name, q.name));
            }
        }
    }
    if !problems.is_empty() {
        problems.sort();
        problems.dedup();
        bail!("this would leave the system broken:\n  {}", problems.join("\n  "));
    }
    Ok(())
}

/// Dependencies first. Cycles (rare, e.g. a library and its tools) keep
/// their relative order.
fn order(install: Vec<Install>) -> Vec<Install> {
    let names: Vec<String> = install.iter().map(|i| i.sp.pkg.name.clone()).collect();
    let mut done: BTreeSet<usize> = BTreeSet::new();
    let mut out = vec![];
    fn visit(i: usize, install: &[Install], names: &[String], done: &mut BTreeSet<usize>, stack: &mut BTreeSet<usize>, out: &mut Vec<usize>) {
        if done.contains(&i) || !stack.insert(i) {
            return;
        }
        for dep in &install[i].sp.pkg.depends {
            let d = parse_dep(dep);
            if let Some(j) = (0..names.len()).find(|&j| d.satisfied_by(&install[j].sp.pkg)) {
                visit(j, install, names, done, stack, out);
            }
        }
        stack.remove(&i);
        if done.insert(i) {
            out.push(i);
        }
    }
    for i in 0..install.len() {
        visit(i, &install, &names, &mut done, &mut BTreeSet::new(), &mut out);
    }
    let mut slots: Vec<Option<Install>> = install.into_iter().map(Some).collect();
    out.into_iter().map(|i| slots[i].take().unwrap()).collect()
}


/// What `update` may take: everything from forge; from upstream only
/// upgrades of what came from upstream and forge doesn't have yet, and
/// never an upstream package's replaces, nor forge's of a prebuilt name.
pub fn update_repo(cfg: &crate::config::Config, installed: &[Package], repo: &[SyncPkg]) -> Vec<SyncPkg> {
    let forge: std::collections::HashSet<&str> = repo.iter().filter(|sp| !cfg.is_upstream(&sp.repo)).map(|sp| sp.pkg.name.as_str()).collect();
    let have: std::collections::HashSet<&str> = installed.iter().map(|p| p.name.as_str()).collect();
    repo.iter()
        .filter(|sp| !cfg.is_upstream(&sp.repo) || (have.contains(sp.pkg.name.as_str()) && !forge.contains(sp.pkg.name.as_str())))
        .map(|sp| {
            let mut sp = sp.clone();
            if cfg.is_upstream(&sp.repo) {
                sp.pkg.replaces.clear();
            } else {
                sp.pkg.replaces.retain(|r| !cfg.is_prebuilt(parse_dep(r).name));
            }
            sp
        })
        .collect()
}

/// The lists an app's root installs and updates from: forge's builds for
/// apps first (made against the distro's libraries), then the distro's, which
/// are built against each other, and forge only for what neither has. Mixing
/// forge's own libraries with the distro's programs breaks when their
/// versions part (forge's icu ahead of what the distro's Qt links).
/// An app in `apps_from_forge` gets forge's lists alone: a root with nothing
/// of the distro's in it has nothing to mix.
pub fn app_repo(cfg: &crate::config::Config, app: &str, repo: &[SyncPkg]) -> Vec<SyncPkg> {
    if cfg.app_from_forge(app) {
        let mut v: Vec<SyncPkg> = repo.iter().filter(|sp| !cfg.is_upstream(&sp.repo) && !cfg.is_apps(&sp.repo)).cloned().collect();
        for sp in &mut v {
            sp.pkg.replaces.clear();
        }
        return v;
    }
    let rank = |sp: &SyncPkg| if cfg.is_apps(&sp.repo) { 0 } else if cfg.is_upstream(&sp.repo) { 1 } else { 2 };
    let covered: std::collections::HashSet<&str> = repo.iter().filter(|sp| rank(sp) < 2).map(|sp| sp.pkg.name.as_str()).collect();
    let mut v: Vec<SyncPkg> = repo.iter().filter(|sp| rank(sp) < 2 || !covered.contains(sp.pkg.name.as_str())).cloned().collect();
    // forge's replacements (makepkg for pacman) are for the system, not an app.
    for sp in v.iter_mut().filter(|sp| !cfg.is_upstream(&sp.repo)) {
        sp.pkg.replaces.clear();
    }
    v.sort_by_key(|sp| rank(sp));
    v
}

#[cfg(test)]
mod app_repo_tests {
    use super::*;

    #[test]
    fn apps_repo_then_distro_then_forge() {
        let cfg: crate::config::Config = toml::from_str("[[repos]]\nname = \"forge\"\nserver = \"x\"\n[[repos]]\nname = \"sandboxed\"\nserver = \"y\"\napps = true\n[[upstream]]\nname = \"world\"\nmirrorlist = \"/m\"\n").unwrap();
        let sp = |repo: &str, name: &str| SyncPkg { repo: repo.into(), filename: String::new(), csize: 0, sha256: String::new(), pkg: Package { name: name.into(), version: "1".into(), ..Default::default() } };
        let list = vec![sp("forge", "icu"), sp("forge", "zoom"), sp("sandboxed", "inkscape"), sp("world", "icu"), sp("world", "inkscape")];
        let got: Vec<(String, String)> = app_repo(&cfg, "app", &list).into_iter().map(|s| (s.repo, s.pkg.name)).collect();
        let want: Vec<(String, String)> = [("sandboxed", "inkscape"), ("world", "icu"), ("world", "inkscape"), ("forge", "zoom")].iter().map(|(a, b)| (a.to_string(), b.to_string())).collect();
        assert_eq!(got, want);
    }

    #[test]
    fn an_app_from_forge_gets_forges_lists_alone() {
        let cfg: crate::config::Config =
            toml::from_str("apps_from_forge = [\"zoom\"]\n[[repos]]\nname = \"forge\"\nserver = \"x\"\n[[upstream]]\nname = \"world\"\nmirrorlist = \"/m\"\n").unwrap();
        let sp = |repo: &str, name: &str| SyncPkg { repo: repo.into(), filename: String::new(), csize: 0, sha256: String::new(), pkg: Package { name: name.into(), version: "1".into(), ..Default::default() } };
        let list = vec![sp("forge", "icu"), sp("forge", "zoom"), sp("world", "icu"), sp("world", "gtk3")];
        let names = |app: &str| app_repo(&cfg, app, &list).into_iter().map(|s| format!("{}/{}", s.repo, s.pkg.name)).collect::<Vec<_>>();
        assert_eq!(names("zoom"), ["forge/icu", "forge/zoom"]);
        assert_eq!(names("blender"), ["world/icu", "world/gtk3", "forge/zoom"]);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pkg(name: &str, version: &str, deps: &[&str]) -> Package {
        Package {
            name: name.into(),
            version: version.into(),
            explicit: true,
            build_date: 1,
            depends: deps.iter().map(|s| s.to_string()).collect(),
            ..Default::default()
        }
    }
    fn sp(p: Package) -> SyncPkg {
        SyncPkg { repo: "forge".into(), filename: format!("{}-{}.pkg.tar.zst", p.name, p.version), csize: 0, sha256: String::new(), pkg: p }
    }
    fn prot() -> Vec<String> {
        crate::config::Config::default().protect
    }
    fn names(plan: &Plan) -> Vec<&str> {
        plan.install.iter().map(|i| i.sp.pkg.name.as_str()).collect()
    }

    #[test]
    fn installs_with_dependencies_in_order() {
        let installed = vec![pkg("glibc", "2.42-1", &[])];
        let repo = vec![sp(pkg("glibc", "2.42-1", &[])), sp(pkg("app", "1-1", &["libfoo>=2", "glibc"])), sp(pkg("libfoo", "2.1-1", &["glibc"]))];
        let plan = install(&installed, &repo, &["app".into()]).unwrap();
        assert_eq!(names(&plan), ["libfoo", "app"]);
        assert!(plan.install[1].explicit && !plan.install[0].explicit);
        assert_eq!(plan.install[0].why, Why::Dependency("app".into()));
    }

    #[test]
    fn a_named_target_answers_for_what_it_provides() {
        let mut jack2 = pkg("jack2", "1-1", &[]);
        jack2.provides = vec!["jack".into()];
        let mut pw = pkg("pipewire-jack", "1-1", &[]);
        pw.provides = vec!["jack".into()];
        pw.conflicts = vec!["jack2".into()];
        let mut pw_repo = sp(pw);
        pw_repo.repo = "forge".into();
        let mut jack2_repo = sp(jack2);
        jack2_repo.repo = "extra".into();
        let plan = install(&[], &[pw_repo, jack2_repo], &["jack".into(), "jack2".into()]).unwrap();
        assert_eq!(names(&plan), ["jack2"]);
    }

    #[test]
    fn install_by_name_never_downgrades() {
        let installed = vec![pkg("zstd", "1.5.7-4.1", &[])];
        let plan = install(&installed, &[sp(pkg("zstd", "1.5.7-3", &[]))], &["zstd".into()]).unwrap();
        assert!(plan.install.is_empty());
        assert!(plan.notes[0].contains("newer than the repo"));
        let mut local = sp(pkg("zstd", "1.5.7-3", &[]));
        local.repo = "local".into();
        assert_eq!(install(&installed, &[local], &["zstd".into()]).unwrap().install.len(), 1);
    }

    #[test]
    fn update_swaps_imported_packages_for_the_repos_builds() {
        let mut older = pkg("a", "2-1", &[]);
        older.repo = crate::pacman::IMPORTED.into();
        let mut same = pkg("b", "1-1", &[]);
        same.repo = crate::pacman::IMPORTED.into();
        let plain = pkg("c", "2-1", &[]);
        let repo = vec![sp(pkg("a", "1-1", &[])), sp(pkg("b", "1-1", &[])), sp(pkg("c", "1-1", &[]))];
        let plan = update(&[older, same, plain], &repo, &[]).unwrap();
        assert_eq!(names(&plan), ["a", "b"], "imported ones move to the repo's build; others never go back without --downgrade");
    }

    #[test]
    fn missing_dependency_is_an_error() {
        let repo = vec![sp(pkg("app", "1-1", &["nothere"]))];
        let e = install(&[], &repo, &["app".into()]).unwrap_err().to_string();
        assert!(e.contains("needs nothere"), "{e}");
    }

    #[test]
    fn update_takes_newer_rebuilt_and_replacing_packages() {
        let mut old_lib = pkg("lib", "1-1", &[]);
        old_lib.explicit = false;
        let installed = vec![pkg("a", "1-1", &[]), pkg("b", "2-1", &[]), old_lib, pkg("held", "1-1", &[])];
        let mut rebuilt_b = pkg("b", "2-1", &[]);
        rebuilt_b.build_date = 2;
        let mut newlib = pkg("newlib", "1-1", &[]);
        newlib.replaces = vec!["lib".into()];
        let repo = vec![sp(pkg("a", "1.1-1", &[])), sp(rebuilt_b), sp(newlib), sp(pkg("held", "2-1", &[]))];
        let plan = update(&installed, &repo, &["held".into()]).unwrap();
        let mut n = names(&plan);
        n.sort();
        assert_eq!(n, ["a", "b", "newlib"]);
        assert_eq!(plan.install.iter().find(|i| i.sp.pkg.name == "b").unwrap().why, Why::Rebuild);
        let nl = plan.install.iter().find(|i| i.sp.pkg.name == "newlib").unwrap();
        assert!(!nl.explicit, "inherits the replaced package's reason");
        assert_eq!(plan.remove[0].name, "lib");
    }

    #[test]
    fn replaces_matches_names_not_provides() {
        // booster-git replaces booster; ukigen only provides booster.
        let mut ukigen = pkg("ukigen", "0.1.5-1", &[]);
        ukigen.provides = vec!["booster".into()];
        let mut booster = pkg("booster-git", "0.13-1", &[]);
        booster.replaces = vec!["booster".into()];
        let plan = update(&[ukigen.clone()], &[sp(ukigen), sp(booster)], &[]).unwrap();
        assert!(plan.is_empty(), "ukigen must stay");
    }

    #[test]
    fn update_reports_a_repo_rollback_and_follows_it_on_request() {
        let installed = vec![pkg("a", "2-1", &[])];
        let repo = vec![sp(pkg("a", "1-1", &[]))];
        let plan = update(&installed, &repo, &[]).unwrap();
        assert!(plan.install.is_empty());
        assert!(plan.notes.iter().any(|n| n.contains("a: installed 2-1 > forge 1-1")), "{:?}", plan.notes);
        let plan = update_with(&installed, &repo, &[], true).unwrap();
        assert_eq!(names(&plan), ["a"]);
    }

    #[test]
    fn update_skips_forge_replacing_a_prebuilt_name() {
        let cfg = crate::config::Config { prebuilt: vec!["*".into()], upstream: vec![crate::config::Upstream { name: "core".into(), mirrorlist: "/m".into(), distro: None, build_only: false, apps: false }], ..Default::default() };
        let installed = vec![pkg("base-devel", "1-2", &[])];
        let mut ours = pkg("native-base-devel", "1-2", &["native-base"]);
        ours.replaces = vec!["base-devel".into()];
        let mut theirs = sp(pkg("base-devel", "1-2", &[]));
        theirs.repo = "core".into();
        let repo = update_repo(&cfg, &installed, &[sp(ours), theirs]);
        assert!(update(&installed, &repo, &[]).unwrap().install.is_empty());
    }

    #[test]
    fn update_never_moves_a_held_package_for_a_dependent() {
        let installed = vec![pkg("lib", "1-1", &[]), pkg("app", "1-1", &["lib"])];
        let repo = vec![sp(pkg("lib", "2-1", &[])), sp(pkg("app", "2-1", &["lib>=2"]))];
        let e = update(&installed, &repo, &["lib".into()]).unwrap_err().to_string();
        assert!(e.contains("lib (held; app needs 2-1)"), "{e}");
    }

    #[test]
    fn upgrade_that_breaks_a_dependent_is_refused() {
        let installed = vec![pkg("lib", "1-1", &[]), pkg("app", "1-1", &["lib<2"])];
        let repo = vec![sp(pkg("lib", "2-1", &[])), sp(pkg("app", "1-1", &["lib<2"]))];
        let e = update(&installed, &repo, &[]).unwrap_err().to_string();
        assert!(e.contains("app needs lib<2"), "{e}");
    }

    #[test]
    fn conflicts() {
        let installed = vec![pkg("foo", "1-1", &[])];
        let mut git = pkg("foo-git", "2-1", &[]);
        git.conflicts = vec!["foo".into()];
        git.provides = vec!["foo".into()];
        let mut other = pkg("bar", "1-1", &[]);
        other.conflicts = vec!["foo".into()];
        let repo = vec![sp(git), sp(other)];
        let plan = install(&installed, &repo, &["foo-git".into()]).unwrap();
        assert_eq!(plan.remove[0].name, "foo");
        let e = install(&installed, &repo, &["bar".into()]).unwrap_err().to_string();
        assert!(e.contains("conflicts with installed foo"), "{e}");
    }

    #[test]
    fn removes_unneeded_dependencies() {
        let mut lib = pkg("lib", "1-1", &[]);
        lib.explicit = false;
        let mut shared = pkg("shared", "1-1", &[]);
        shared.explicit = false;
        let installed = vec![pkg("glibc", "1-1", &[]), pkg("app", "1-1", &["lib", "shared"]), pkg("other", "1-1", &["shared"]), lib, shared];
        let plan = remove(&installed, &["app".into()], RemoveHow::default(), &prot()).unwrap();
        let n: Vec<&str> = plan.remove.iter().map(|r| r.name.as_str()).collect();
        assert_eq!(n, ["app", "lib"]);
        let e = remove(&installed, &["shared".into()], RemoveHow::default(), &prot()).unwrap_err().to_string();
        assert!(e.contains("needed by app, other"), "{e}");
        let plan = remove(&installed, &["shared".into()], RemoveHow { cascade: true, ..Default::default() }, &prot()).unwrap();
        assert_eq!(plan.remove.len(), 4);
        assert!(remove(&installed, &["glibc".into()], RemoveHow::default(), &prot()).is_err());
    }

    #[test]
    fn remove_leaves_what_another_package_still_provides() {
        let mut gtk = pkg("portal-gtk", "1-1", &[]);
        gtk.provides = vec!["portal-impl".into()];
        let mut plain = pkg("portal-plain", "1-1", &[]);
        plain.provides = vec!["portal-impl".into()];
        let installed = vec![pkg("niri", "1-1", &["portal-impl"]), gtk, plain];
        let gone = |t: &[&str], how: RemoveHow| remove(&installed, &t.iter().map(|s| s.to_string()).collect::<Vec<_>>(), how, &[]).map(|p| p.remove.iter().map(|r| r.name.clone()).collect::<Vec<_>>());
        assert_eq!(gone(&["portal-gtk"], RemoveHow::default()).unwrap(), ["portal-gtk"]);
        assert_eq!(gone(&["portal-gtk"], RemoveHow { cascade: true, ..Default::default() }).unwrap(), ["portal-gtk"]);
        assert!(gone(&["portal-gtk", "portal-plain"], RemoveHow::default()).unwrap_err().to_string().contains("needed by niri"));
    }

    #[test]
    fn remove_flags_work_like_pacmans() {
        let mut lib = pkg("libfoo", "1-1", &[]);
        lib.explicit = false;
        let installed = vec![pkg("app", "1-1", &["libfoo"]), lib, pkg("tool", "1-1", &["app"])];
        let rm = |how: RemoveHow, t: &str| remove(&installed, &[t.into()], how, &[]);
        let gone = |p: &Plan| p.remove.iter().map(|r| r.name.clone()).collect::<Vec<_>>();
        // -Rs: refused while tool needs app.
        assert!(rm(RemoveHow::default(), "app").unwrap_err().to_string().contains("needed by tool"));
        // -Rsc: tool goes too, and libfoo with them.
        assert_eq!(gone(&rm(RemoveHow { cascade: true, ..Default::default() }, "app").unwrap()), ["app", "libfoo", "tool"]);
        // -R: the dependency stays.
        assert_eq!(gone(&rm(RemoveHow { keep_deps: true, ..Default::default() }, "tool").unwrap()), ["tool"]);
        // -Rdd: app goes though tool needs it; libfoo stays (plain -R).
        assert_eq!(gone(&rm(RemoveHow { nodeps: true, keep_deps: true, ..Default::default() }, "app").unwrap()), ["app"]);
        // -n is carried to the transaction.
        assert!(rm(RemoveHow { purge: true, cascade: true, ..Default::default() }, "app").unwrap().purge);
        assert!(rm(RemoveHow { nodeps: true, cascade: true, ..Default::default() }, "app").is_err());
    }
}
