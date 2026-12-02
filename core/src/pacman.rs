//! pacman's desc format: what the repo databases describe packages in.

use crate::pkginfo::Package;

/// Each value line of a desc file with its section's key, and whether it's
/// the section's first line.
pub fn desc_lines<'a>(text: &'a str, mut f: impl FnMut(&'a str, &'a str, bool)) {
    let mut key = None;
    let mut first = false;
    for line in text.lines() {
        if line.len() > 2 && line.starts_with('%') && line.ends_with('%') {
            key = Some(&line[1..line.len() - 1]);
            first = true;
        } else if line.is_empty() {
            key = None;
        } else if let Some(k) = key {
            f(k, line, first);
            first = false;
        }
    }
}

pub fn parse_desc(text: &str) -> Package {
    let mut p = Package { explicit: true, ..Default::default() };
    desc_lines(text, |k, v, first| {
        let one = |s: &mut String| {
            if first {
                *s = v.to_string()
            }
        };
        let num = |n: &mut i64| {
            if first {
                *n = v.parse().unwrap_or(0)
            }
        };
        match k {
            "NAME" => one(&mut p.name),
            "VERSION" => one(&mut p.version),
            "BASE" => one(&mut p.base),
            "DESC" => one(&mut p.description),
            "URL" => one(&mut p.url),
            "ARCH" => one(&mut p.arch),
            "BUILDDATE" => num(&mut p.build_date),
            "INSTALLDATE" => num(&mut p.install_date),
            "PACKAGER" => one(&mut p.packager),
            "SIZE" => num(&mut p.size),
            // pacman writes REASON 1 for dependencies and leaves it out for explicit installs.
            "REASON" if first => p.explicit = v != "1",
            "INSTALLED_DB" => one(&mut p.repo),
            "LICENSE" => p.licenses.push(v.to_string()),
            "GROUPS" => p.groups.push(v.to_string()),
            "DEPENDS" => p.depends.push(v.to_string()),
            "OPTDEPENDS" => p.optdepends.push(v.to_string()),
            "PROVIDES" => p.provides.push(v.to_string()),
            "CONFLICTS" => p.conflicts.push(v.to_string()),
            "REPLACES" => p.replaces.push(v.to_string()),
            _ => {}
        }
    });
    p
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_desc() {
        let p = parse_desc(
            "%NAME%\nbash\n\n%VERSION%\n5.3.20-2\n\n%BASE%\nbash\n\n%REASON%\n1\n\n%DEPENDS%\nreadline\nlibreadline.so=8-64\nglibc\n\n%OPTDEPENDS%\nbash-completion: for tab completion\n\n%PROVIDES%\nsh\n",
        );
        assert_eq!(p.name, "bash");
        assert_eq!(p.version, "5.3.20-2");
        assert!(!p.explicit);
        assert_eq!(p.depends, ["readline", "libreadline.so=8-64", "glibc"]);
        assert_eq!(p.provides, ["sh"]);
        assert!(parse_desc("%NAME%\nfoo\n\n%VERSION%\n1-1\n").explicit);
    }
}
