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
}
