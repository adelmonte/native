//! The dependency graph of installed packages: who needs what, why a package
//! is installed, and what nothing needs any more.

use crate::pkginfo::{Package, dep_name, optdep, parse_dep};
use std::collections::{BTreeMap, BTreeSet, VecDeque};

pub struct Graph<'a> {
    pkgs: BTreeMap<&'a str, &'a Package>,
    /// For each name (package or provided name), the packages that satisfy it.
    providers: BTreeMap<&'a str, Vec<&'a str>>,
    /// For each package, the packages that depend on it.
    needed_by: BTreeMap<&'a str, BTreeSet<&'a str>>,
}

impl<'a> Graph<'a> {
    pub fn new(pkgs: &'a [Package]) -> Graph<'a> {
        let mut providers: BTreeMap<&str, Vec<&str>> = BTreeMap::new();
        for p in pkgs {
            providers.entry(&p.name).or_default().push(&p.name);
            for prov in &p.provides {
                providers.entry(dep_name(prov)).or_default().push(&p.name);
            }
        }
        let by_name: BTreeMap<&str, &Package> = pkgs.iter().map(|p| (p.name.as_str(), p)).collect();
        let mut needed_by: BTreeMap<&str, BTreeSet<&str>> = BTreeMap::new();
        for p in pkgs {
            for d in &p.depends {
                // The name finds the candidates; the version decides
                // (libcrypto.so=4 isn't met by a package providing libcrypto.so=3).
                let dep = parse_dep(d);
                for &q in providers.get(dep.name).map(Vec::as_slice).unwrap_or(&[]) {
                    if q != p.name && dep.satisfied_by(by_name[q]) {
                        needed_by.entry(q).or_default().insert(&p.name);
                    }
                }
            }
        }
        Graph { pkgs: by_name, providers, needed_by }
    }

    pub fn get(&self, name: &str) -> Option<&'a Package> {
        self.pkgs.get(name).copied()
    }

    /// The installed packages that satisfy a dependency string.
    pub fn resolve(&self, dep: &str) -> Vec<&'a str> {
        let d = parse_dep(dep);
        self.providers.get(d.name).map(Vec::as_slice).unwrap_or(&[]).iter().copied().filter(|q| d.satisfied_by(self.pkgs[q])).collect()
    }

    pub fn needed_by(&self, name: &str) -> Vec<&'a str> {
        self.needed_by.get(name).map(|s| s.iter().copied().collect()).unwrap_or_default()
    }

    /// Installed packages that list `name` as an optional dependency, with their reason.
    pub fn optional_for(&self, name: &str) -> Vec<(&'a str, &'a str)> {
        let mut out = vec![];
        for p in self.pkgs.values() {
            for o in &p.optdepends {
                let (dep, why) = optdep(o);
                if self.resolve(dep).contains(&name) {
                    out.push((p.name.as_str(), why));
                }
            }
        }
        out
    }

    /// Why `name` is installed: for each explicitly installed package that
    /// (directly or not) depends on it, the shortest chain from that package
    /// down to `name`. Empty if `name` is explicit itself or nothing needs it.
    pub fn why(&self, name: &str) -> Vec<Vec<&'a str>> {
        let Some(start) = self.pkgs.get_key_value(name).map(|(k, _)| *k) else { return vec![] };
        let mut parent: BTreeMap<&str, &str> = BTreeMap::new();
        let mut seen = BTreeSet::from([start]);
        let mut queue = VecDeque::from([start]);
        let mut roots = vec![];
        while let Some(n) = queue.pop_front() {
            for up in self.needed_by(n) {
                if seen.insert(up) {
                    parent.insert(up, n);
                    if self.pkgs[up].explicit {
                        roots.push(up);
                    }
                    queue.push_back(up);
                }
            }
        }
        roots
            .into_iter()
            .map(|r| {
                let mut chain = vec![r];
                let mut n = r;
                while let Some(&next) = parent.get(n) {
                    chain.push(next);
                    n = next;
                }
                chain
            })
            .collect()
    }

    /// Dependencies that nothing needs any more, including ones only needed
    /// by other such packages (what `native remove` would take along).
    pub fn orphans(&self) -> Vec<&'a str> {
        let mut gone: BTreeSet<&str> = BTreeSet::new();
        loop {
            let more: Vec<&str> = self
                .pkgs
                .values()
                .filter(|p| !p.explicit && !gone.contains(p.name.as_str()))
                .filter(|p| self.needed_by(&p.name).iter().all(|q| gone.contains(q)))
                .map(|p| p.name.as_str())
                .collect();
            if more.is_empty() {
                break;
            }
            gone.extend(more);
        }
        gone.into_iter().collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pkg(name: &str, explicit: bool, deps: &[&str], provides: &[&str]) -> Package {
        Package {
            name: name.into(),
            version: "1-1".into(),
            explicit,
            depends: deps.iter().map(|s| s.to_string()).collect(),
            provides: provides.iter().map(|s| s.to_string()).collect(),
            ..Default::default()
        }
    }

    #[test]
    fn why_and_orphans() {
        let pkgs = vec![
            pkg("firefox", true, &["gtk3", "libfoo.so=1-64"], &[]),
            pkg("thunderbird", true, &["gtk3>=3.24"], &[]),
            pkg("gtk3", false, &["libcups"], &[]),
            pkg("libcups", false, &[], &[]),
            pkg("foo", false, &[], &["libfoo.so=1-64"]),
            pkg("old", false, &["older"], &[]),
            pkg("older", false, &[], &[]),
        ];
        let mut pkgs = pkgs;
        pkgs[2].version = "3.24.51-1".into();
        let g = Graph::new(&pkgs);
        assert_eq!(g.needed_by("gtk3"), ["firefox", "thunderbird"]);
        assert_eq!(g.needed_by("foo"), ["firefox"]);
        let mut why = g.why("libcups");
        why.sort();
        assert_eq!(why, [vec!["firefox", "gtk3", "libcups"], vec!["thunderbird", "gtk3", "libcups"]]);
        assert!(g.why("firefox").is_empty());
        assert_eq!(g.orphans(), ["old", "older"]);
    }

    #[test]
    fn a_provided_library_must_be_the_version_asked_for() {
        // openssl provides libcrypto.so=4, openssl-3 provides libcrypto.so=3.
        let pkgs = vec![
            pkg("curl", true, &["openssl", "libcrypto.so=4-64"], &[]),
            pkg("python", true, &["libcrypto.so=3-64"], &[]),
            pkg("openssl", false, &[], &["libcrypto.so=4-64"]),
            pkg("openssl-3", false, &[], &["libcrypto.so=3-64"]),
            pkg("gtk3", false, &[], &[]),
            pkg("app", true, &["gtk3>=9"], &[]),
        ];
        let g = Graph::new(&pkgs);
        assert_eq!(g.needed_by("openssl"), ["curl"]);
        assert_eq!(g.needed_by("openssl-3"), ["python"]);
        assert_eq!(g.resolve("libcrypto.so=3-64"), ["openssl-3"]);
        assert_eq!(g.resolve("libcrypto.so"), ["openssl", "openssl-3"]);
        // gtk3 1-1 doesn't meet gtk3>=9: nothing installed needs it.
        assert!(g.needed_by("gtk3").is_empty());
    }
}
