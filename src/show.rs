//! The read-only commands' output: list, info, why, history, search, and
//! the plan a transaction shows before asking.

use crate::db::HistoryRow;
use crate::graph::Graph;
use crate::pkginfo::Package;
use crate::resolve::{Plan, Why};
use crate::syncdb::SyncPkg;
use crate::ui::{self, BLUE, DIM, FROST, GREEN, ORANGE, PURPLE, RED, SNOW, TEAL, YELLOW, b, c, cb, d, pad, vis};
use native_core::out;
use std::collections::{BTreeMap, HashMap};

pub fn repo_tag(repo: &str) -> String {
    match repo {
        "" => d("unknown"),
        "local" => c(PURPLE, repo),
        "tree" => c(TEAL, repo),
        r if native_core::config::is_buildbot(r) => c(FROST, repo),
        _ => c(BLUE, repo),
    }
}

fn action_color(action: &str) -> ui::Rgb {
    match action {
        "installed" => GREEN,
        "removed" => RED,
        "downgraded" => ORANGE,
        "reinstalled" => TEAL,
        "upgraded" => FROST,
        _ => DIM,
    }
}

/// Words wrapped to the terminal, every line after the first indented.
fn wrapped(words: &[String], indent: usize) -> String {
    let w = ui::width().saturating_sub(indent).max(20);
    let mut lines: Vec<String> = vec![String::new()];
    for word in words {
        let cur = lines.last_mut().unwrap();
        if !cur.is_empty() && vis(cur) + 1 + vis(word) > w {
            lines.push(word.clone());
        } else {
            if !cur.is_empty() {
                cur.push(' ');
            }
            cur.push_str(word);
        }
    }
    lines.join(&format!("\n{}", " ".repeat(indent)))
}

pub fn list(pkgs: &[Package], notes: &BTreeMap<String, String>, keep: impl Fn(&Package) -> bool) {
    let shown: Vec<&Package> = pkgs.iter().filter(|p| keep(p)).collect();
    if !ui::on() {
        for p in shown {
            match notes.get(&p.name) {
                Some(n) => out!("{} {}  {n}", p.name, p.version),
                None => out!("{} {}", p.name, p.version),
            }
        }
        return;
    }
    let nw = shown.iter().map(|p| p.name.len()).max().unwrap_or(0).min(32);
    let vw = shown.iter().map(|p| p.version.len()).max().unwrap_or(0).min(24);
    for p in &shown {
        let mark = if p.explicit { cb(FROST, "●") } else { d("○") };
        let note = notes.get(&p.name).map(|n| c(GREEN, format!("  {n}"))).unwrap_or_default();
        out!("{mark} {} {} {}{note}", pad(&b(&p.name), nw), pad(&d(&p.version), vw), repo_tag(&p.repo));
    }
    let explicit = shown.iter().filter(|p| p.explicit).count();
    out!("");
    out!("{}", d(format!("{} packages · {} explicit {} · {} dependencies {}", shown.len(), explicit, "●", shown.len() - explicit, "○")));
}

pub fn info(p: &Package, g: &Graph, note: Option<String>) {
    out!("{} {} {}", cb(FROST, &p.name), b(&p.version), repo_tag(&p.repo));
    if !p.description.is_empty() {
        out!("{}", c(SNOW, &p.description));
    }
    out!("");
    let k = 14;
    let row = |key: &str, v: String| {
        if !vis(&v).eq(&0) {
            out!("{}{v}", pad(&d(key), k));
        }
    };
    let list = |items: Vec<String>| wrapped(&items, k);
    row("installed", if p.explicit { c(FROST, "explicitly") } else { d("as a dependency") });
    row("note", note.map(|n| c(GREEN, n)).unwrap_or_default());
    row("size", ui::human(p.size.max(0) as u64));
    row("url", c(BLUE, &p.url));
    row("license", p.licenses.join(" "));
    row("depends on", list(p.depends.clone()));
    row("needed by", list(g.needed_by(&p.name).iter().map(b).collect()));
    row("optional for", list(g.optional_for(&p.name).iter().map(|(n, _)| n.to_string()).collect()));
    row("provides", list(p.provides.clone()));
    row("conflicts", list(p.conflicts.clone()));
    row("config files", list(p.backup.iter().map(|(f, _)| format!("/{f}")).collect()));
    row("packager", d(&p.packager));
}

/// A package the repos have that isn't installed.
/// A package only a tree's list has: what the list says.
pub fn tree_info(name: &str, t: &native_core::tree::TreePkg) {
    out!("{} {} {}", cb(FROST, name), b(&t.version), repo_tag("tree"));
    if !t.description.is_empty() {
        out!("{}", c(SNOW, &t.description));
    }
    out!("");
    let k = 14;
    let row = |key: &str, v: String| {
        if vis(&v) > 0 {
            out!("{}{v}", pad(&d(key), k));
        }
    };
    row("installed", c(YELLOW, "no"));
    row("built", c(YELLOW, "not by your build server yet"));
    row("from", if t.source.is_empty() { "the official tree".to_string() } else { format!("a user submission, {}", t.source) });
    if t.name != name {
        row("build file", t.name.clone());
    }
    row("tested", if t.status == "built" { c(GREEN, "built once as it is") } else { d("not built here yet") });
    row("needs", c(ORANGE, &t.needs));
    row("uses X11", if t.x11 { "yes".to_string() } else { String::new() });
    row("note", t.note.clone());
    if t.system {
        row("system", c(ORANGE, "touches the system: look at its build file first"));
    }
    out!("");
    out!("{}", d(if t.source.is_empty() { format!("`sudo native install {name}` asks the build server to take it from the tree and build it") } else { format!("`sudo native install {name}` shows its build file, then asks the build server to take it and build it") }));
}

pub fn repo_info(sp: &SyncPkg, g: &Graph) {
    let p = &sp.pkg;
    out!("{} {} {}", cb(FROST, &p.name), b(&p.version), repo_tag(&sp.repo));
    if !p.description.is_empty() {
        out!("{}", c(SNOW, &p.description));
    }
    out!("");
    let k = 14;
    let row = |key: &str, v: String| {
        if vis(&v) > 0 {
            out!("{}{v}", pad(&d(key), k));
        }
    };
    let list = |items: Vec<String>| wrapped(&items, k);
    row("installed", c(YELLOW, "no"));
    row("download", ui::human(sp.csize));
    row("size", ui::human(p.size.max(0) as u64));
    row("url", c(BLUE, &p.url));
    row("license", p.licenses.join(" "));
    let deps: Vec<String> = p
        .depends
        .iter()
        .map(|dep| {
            let name = crate::pkginfo::parse_dep(dep).name.to_string();
            if g.get(&name).is_some() { c(GREEN, dep) } else { c(YELLOW, dep) }
        })
        .collect();
    row("depends on", list(deps));
    row("optional", list(p.optdepends.clone()));
    row("provides", list(p.provides.clone()));
    row("conflicts", list(p.conflicts.clone()));
    row("packager", d(&p.packager));
}

pub fn why(name: &str, p: &Package, g: &Graph, note: Option<String>) {
    let how = if p.explicit { c(FROST, "installed explicitly") } else { d("installed as a dependency") };
    out!("{} {} {how}", cb(FROST, name), d(&p.version));
    match &note {
        Some(n) => out!("  {} {}", d("note"), c(GREEN, n)),
        None if p.explicit => out!("  {} {}", d("note"), d("none yet: native note <pkg> \"why\"")),
        None => {}
    }
    let mut chains = g.why(name);
    if chains.is_empty() && !p.explicit {
        out!("  {} nothing needs it any more", cb(YELLOW, "orphan:"));
    }
    if !chains.is_empty() {
        chains.sort_by(|a, b| a.len().cmp(&b.len()).then_with(|| a.cmp(b)));
        out!("  {}", d(if p.explicit { "also needed by" } else { "needed by" }));
        let n = chains.len();
        for (i, chain) in chains.iter().enumerate() {
            let branch = if i + 1 == n { "└─" } else { "├─" };
            // Chains run from what you installed down to this package.
            let upto = &chain[..chain.len().saturating_sub(1)];
            let path: Vec<String> = upto.iter().enumerate().map(|(j, s)| if j == 0 { cb(FROST, s) } else { s.to_string() }).collect();
            let path = path.join(&d(" → "));
            out!("  {} {path}", d(branch));
        }
    }
    let opt = g.optional_for(name);
    if !opt.is_empty() {
        out!("  {}", d("optional for"));
        let n = opt.len();
        for (i, (who, why)) in opt.iter().enumerate() {
            let branch = if i + 1 == n { "└─" } else { "├─" };
            out!("  {} {}{}", d(branch), b(who), if why.is_empty() { String::new() } else { d(format!("  {why}")) });
        }
    }
}

pub fn history(rows: &[HistoryRow]) {
    if !ui::on() {
        for h in rows {
            out!("{}  {:12} {} {}", h.time, h.action, h.package, versions(h, false));
        }
        return;
    }
    let nw = rows.iter().map(|h| h.package.len()).max().unwrap_or(0).min(32);
    let mut day = String::new();
    for h in rows {
        let (date, time) = h.time.split_once(' ').unwrap_or((&h.time, ""));
        if date != day {
            if !day.is_empty() {
                out!("");
            }
            out!("{} {}", cb(FROST, "::"), b(date));
            day = date.to_string();
        }
        out!("   {}  {} {} {}", d(time), c(action_color(&h.action), format!("{:<12}", h.action)), pad(&b(&h.package), nw), versions(h, true));
    }
}

fn versions(h: &HistoryRow, color: bool) -> String {
    match (&h.old_version, &h.new_version) {
        (Some(o), Some(n)) if o != n => {
            if color { format!("{} {} {}", d(o), d("→"), c(GREEN, n)) } else { format!("{o} -> {n}") }
        }
        (_, Some(n)) => if color { d(n) } else { n.clone() },
        (Some(o), None) => if color { d(o) } else { o.clone() },
        _ => String::new(),
    }
}

/// `remarks`: what to say beside a hit from the official tree.
pub fn search(hits: &[&SyncPkg], installed: &HashMap<String, String>, remarks: &HashMap<String, String>) {
    for sp in hits {
        let mark = match installed.get(&sp.pkg.name) {
            Some(v) if v == &sp.pkg.version => cb(GREEN, " ✓ installed"),
            Some(v) => c(YELLOW, format!(" ✓ installed {v}")),
            None if sp.repo == "tree" => d(format!(" {}", remarks.get(&sp.pkg.name).map_or("not built yet", String::as_str))),
            None => String::new(),
        };
        if ui::on() {
            out!("{}{}{} {}{mark}", repo_tag(&sp.repo), d("/"), b(&sp.pkg.name), c(GREEN, &sp.pkg.version));
            out!("    {}", d(&sp.pkg.description));
        } else {
            out!("{}/{} {}{}\n    {}", sp.repo, sp.pkg.name, sp.pkg.version, if mark.is_empty() { "" } else { " [installed]" }, sp.pkg.description);
        }
    }
    if ui::on() {
        out!("");
        out!("{}", d(format!("{} found", hits.len())));
    }
}

/// One line each: name, version, repo, installed mark, description.
pub fn search_lines(hits: &[&SyncPkg], installed: &HashMap<String, String>) {
    let nw = hits.iter().map(|sp| sp.pkg.name.len()).max().unwrap_or(0).min(36);
    let vw = hits.iter().map(|sp| sp.pkg.version.len()).max().unwrap_or(0).min(20);
    let rw = hits.iter().map(|sp| sp.repo.len()).max().unwrap_or(0);
    for sp in hits {
        let mark = if installed.contains_key(&sp.pkg.name) { cb(GREEN, "●") } else { d("○") };
        out!(
            "{} {} {} {} {}",
            pad(&b(&sp.pkg.name), nw),
            pad(&d(&sp.pkg.version), vw),
            pad(&repo_tag(&sp.repo), rw),
            mark,
            d(&sp.pkg.description)
        );
    }
}

/// The plan, grouped: what's removed, upgraded, installed, rebuilt.
pub fn plan(plan: &Plan, to_download: u64) {
    let mut groups: BTreeMap<u8, (&str, Vec<[String; 4]>)> = BTreeMap::new();
    for r in &plan.remove {
        groups.entry(0).or_insert(("Remove", vec![])).1.push([c(RED, &r.name), d(&r.version), String::new(), d(r.why.to_string())]);
    }
    for i in &plan.install {
        let p = &i.sp.pkg;
        let src = if native_core::config::is_buildbot(&i.sp.repo) { String::new() } else { format!("  {}", repo_tag(&i.sp.repo)) };
        let row = match (&i.old, &i.why) {
            (_, Why::Rebuild) => (3, "Rebuild", [b(&p.name), d(&p.version), String::new(), format!("{}{src}", d("same version, new build"))]),
            (Some(o), _) if o != &p.version && crate::version::vercmp(&p.version, o).is_lt() => {
                (2, "Downgrade", [c(ORANGE, &p.name), d(o), format!("{} {}", d("→"), c(ORANGE, &p.version)), src])
            }
            (Some(o), _) if o != &p.version => (1, "Upgrade", [b(&p.name), d(o), format!("{} {}", d("→"), c(GREEN, &p.version)), src]),
            (Some(_), _) => (3, "Reinstall", [b(&p.name), d(&p.version), String::new(), src]),
            (None, Why::Dependency(by)) => (4, "Install", [c(GREEN, &p.name), d(&p.version), String::new(), format!("{}{src}", d(format!("for {by}")))]),
            (None, Why::Replaces(names)) => (4, "Install", [c(GREEN, &p.name), d(&p.version), String::new(), format!("{}{src}", d(format!("replaces {}", names.join(", "))))]),
            (None, _) => (4, "Install", [cb(GREEN, &p.name), d(&p.version), String::new(), src]),
        };
        groups.entry(row.0).or_insert((row.1, vec![])).1.push(row.2);
    }
    let w: [usize; 3] = [0, 1, 2].map(|k| groups.values().flat_map(|(_, rows)| rows.iter().map(move |r| vis(&r[k]))).max().unwrap_or(0).min(36));
    for (title, rows) in groups.values() {
        ui::section(&format!("{title} ({})", rows.len()), "");
        for r in rows {
            out!("   {}  {}  {}  {}", pad(&r[0], w[0]), pad(&r[1], w[1]), pad(&r[2], w[2]), r[3]);
        }
    }
    let n = plan.install.len() + plan.remove.len();
    out!("");
    out!(
        "   {} {}",
        b(format!("{n} {}", if n == 1 { "package" } else { "packages" })),
        d(if to_download > 0 { format!("· {} to download", ui::human(to_download)) } else { "· everything cached".into() })
    );
}
