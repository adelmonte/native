//! Package metadata and dependency strings.

/// An installed package.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Package {
    pub name: String,
    pub version: String,
    pub base: String,
    pub description: String,
    pub url: String,
    pub arch: String,
    pub build_date: i64,
    pub install_date: i64,
    pub packager: String,
    pub size: i64,
    /// Installed on purpose, not only as a dependency.
    pub explicit: bool,
    /// The repo it came from.
    pub repo: String,
    pub licenses: Vec<String>,
    pub groups: Vec<String>,
    pub depends: Vec<String>,
    pub optdepends: Vec<String>,
    pub provides: Vec<String>,
    pub conflicts: Vec<String>,
    pub replaces: Vec<String>,
    /// Paths relative to /, directories ending in '/'.
    pub files: Vec<String>,
    /// Config files and the hash of the version the package shipped.
    pub backup: Vec<(String, String)>,
}

/// A dependency: a name and an optional version constraint.
#[derive(Debug, Clone, PartialEq)]
pub struct Dep<'a> {
    pub name: &'a str,
    pub op: Option<&'a str>,
    pub version: Option<&'a str>,
}

pub fn parse_dep(dep: &str) -> Dep<'_> {
    // An optdepend's description follows ": "; a bare ':' is an epoch.
    let dep = dep.split(": ").next().unwrap_or(dep).trim();
    for op in [">=", "<=", "=", "<", ">"] {
        if let Some(i) = dep.find(op) {
            // "a>=1": make sure ">=" isn't read as ">" then "=".
            if op.len() == 1 && (dep[i..].starts_with(">=") || dep[i..].starts_with("<=")) {
                continue;
            }
            return Dep { name: &dep[..i], op: Some(op), version: Some(&dep[i + op.len()..]) };
        }
    }
    Dep { name: dep, op: None, version: None }
}

impl Dep<'_> {
    /// Does `version` meet this constraint?
    pub fn allows(&self, version: &str) -> bool {
        let (Some(op), Some(want)) = (self.op, self.version) else { return true };
        let ord = crate::version::vercmp(version, want);
        match op {
            ">=" => ord.is_ge(),
            "<=" => ord.is_le(),
            ">" => ord.is_gt(),
            "<" => ord.is_lt(),
            _ => ord.is_eq(),
        }
    }

    /// Does this package (by its name, version and provides) satisfy the
    /// dependency? A provide without a version never satisfies a versioned
    /// dependency, as in pacman.
    pub fn satisfied_by(&self, p: &Package) -> bool {
        if p.name == self.name && self.allows(&p.version) {
            return true;
        }
        p.provides.iter().any(|prov| {
            let pd = parse_dep(prov);
            pd.name == self.name
                && match (self.op, pd.version) {
                    (None, _) => true,
                    (Some(_), Some(v)) => self.allows(v),
                    (Some(_), None) => false,
                }
        })
    }
}

/// "libfoo.so=1-64" -> "libfoo.so", "glibc>=2.40" -> "glibc".
pub fn dep_name(dep: &str) -> &str {
    dep.split(['<', '>', '=']).next().unwrap_or(dep).trim()
}

/// "bash-completion: for tab completion" -> ("bash-completion", "for tab completion").
pub fn optdep(dep: &str) -> (&str, &str) {
    match dep.split_once(':') {
        Some((n, why)) => (dep_name(n), why.trim()),
        None => (dep_name(dep), ""),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dependency_names() {
        assert_eq!(dep_name("libreadline.so=8-64"), "libreadline.so");
        assert_eq!(dep_name("glibc>=2.40"), "glibc");
        assert_eq!(dep_name("zlib"), "zlib");
        assert_eq!(optdep("bash-completion: for tab completion"), ("bash-completion", "for tab completion"));
        assert_eq!(optdep("vulkan-driver"), ("vulkan-driver", ""));
    }

    #[test]
    fn constraints() {
        assert_eq!(parse_dep("glibc>=2.40"), Dep { name: "glibc", op: Some(">="), version: Some("2.40") });
        assert_eq!(parse_dep("zlib"), Dep { name: "zlib", op: None, version: None });
        assert_eq!(parse_dep("libfoo.so=1-64").version, Some("1-64"));
        let glibc = Package { name: "glibc".into(), version: "2.42-1".into(), ..Default::default() };
        assert!(parse_dep("glibc>=2.40").satisfied_by(&glibc));
        assert!(!parse_dep("glibc<2.40").satisfied_by(&glibc));
        assert!(parse_dep("glibc=2.42").satisfied_by(&glibc));
        let bash = Package { name: "bash".into(), version: "5.3-1".into(), provides: vec!["sh".into(), "libreadline.so=8-64".into()], ..Default::default() };
        assert!(parse_dep("sh").satisfied_by(&bash));
        assert!(parse_dep("libreadline.so=8-64").satisfied_by(&bash));
        assert!(!parse_dep("sh>=1").satisfied_by(&bash));
        let pw = Package { name: "libpipewire".into(), version: "1:1.6.12-1".into(), ..Default::default() };
        assert_eq!(parse_dep("libpipewire=1:1.6.12-1").version, Some("1:1.6.12-1"));
        assert!(parse_dep("libpipewire=1:1.6.12-1").satisfied_by(&pw));
        assert!(!parse_dep("libpipewire>=2:1.0").satisfied_by(&pw));
    }
}
