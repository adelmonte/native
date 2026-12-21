//! Reading package files (.native.tar.zst): what a package is
//! (package.toml), its install scripts, and the files it holds.

use crate::pkginfo::Package;
use anyhow::{Context, Result, bail};
use std::io::Read;
use std::path::Path;

/// A package file, read without extracting it.
pub struct PkgFile {
    pub info: Package,
    /// The package's scripts as one script of functions, if it has any.
    pub install: Option<String>,
    pub install_mtime: Option<u64>,
    pub entries: Vec<Entry>,
}

#[derive(Debug, Clone, PartialEq)]
pub enum Kind {
    File,
    Dir,
    Symlink(String),
    Hardlink(String),
}

#[derive(Debug, Clone)]
pub struct Entry {
    /// Relative to /, no leading slash; directories end in '/'.
    pub path: String,
    pub kind: Kind,
}

/// A decompressing reader over a package file.
pub fn archive(path: &Path) -> Result<tar::Archive<Box<dyn Read>>> {
    let f = std::fs::File::open(path).with_context(|| format!("opening {}", path.display()))?;
    let mut magic = [0u8; 4];
    let mut f = std::io::BufReader::new(f);
    {
        use std::io::BufRead;
        let buf = f.fill_buf()?;
        magic[..buf.len().min(4)].copy_from_slice(&buf[..buf.len().min(4)]);
    }
    let r: Box<dyn Read> = match magic {
        [0x28, 0xb5, 0x2f, 0xfd] => Box::new(zstd::Decoder::new(f)?),
        _ => bail!("{}: not a zstd package", path.display()),
    };
    Ok(tar::Archive::new(r))
}

/// Which entries of a package file are its files: the ones under files/,
/// beside package.toml and scripts/.
pub struct Layout;

impl Layout {
    /// The path from / of the file an entry is; None for what describes the package.
    pub fn path(&self, name: &str) -> Option<String> {
        name.trim_start_matches("./").strip_prefix("files/").filter(|r| !r.is_empty()).map(String::from)
    }

    /// A hard link's target, as a path from /.
    pub fn target(&self, to: &str) -> String {
        let to = to.trim_start_matches("./");
        to.strip_prefix("files/").unwrap_or(to).to_string()
    }
}

/// package.toml as a package.
pub fn parse_package_toml(text: &str) -> Result<Package> {
    let t: toml::Table = text.parse().context("reading package.toml")?;
    let one = |k: &str| t.get(k).and_then(|v| v.as_str()).unwrap_or("").to_string();
    let all = |k: &str| -> Vec<String> { t.get(k).and_then(|v| v.as_array()).map(|a| a.iter().filter_map(|v| v.as_str().map(String::from)).collect()).unwrap_or_default() };
    let mut p = Package { explicit: true, ..Default::default() };
    p.name = one("name");
    p.base = one("base");
    p.version = one("version");
    p.description = one("description");
    p.url = one("url");
    p.arch = one("arch");
    p.size = t.get("size").and_then(|v| v.as_integer()).unwrap_or(0);
    p.licenses = all("licenses");
    p.groups = all("groups");
    p.depends = all("depends");
    p.optdepends = all("optional");
    p.provides = all("provides");
    p.conflicts = all("conflicts");
    p.replaces = all("replaces");
    p.backup = all("backup").into_iter().map(|b| (b, String::new())).collect();
    if let Some(b) = t.get("build").and_then(|b| b.as_table()) {
        p.build_date = b.get("date").and_then(|v| v.as_integer()).unwrap_or(0);
        p.packager = b.get("packager").and_then(|v| v.as_str()).unwrap_or("").to_string();
    }
    if p.name.is_empty() || p.version.is_empty() {
        bail!("package.toml names no package or version");
    }
    if p.base.is_empty() {
        p.base = p.name.clone();
    }
    Ok(p)
}

/// The scripts of a .native.tar.zst as the one script of functions the
/// rest of native runs: each function hands its script `before` or `after`
/// and the versions.
fn functions(scripts: &[(String, String)]) -> Option<String> {
    if scripts.is_empty() {
        return None;
    }
    let mut out = String::new();
    for (name, text) in scripts {
        let quoted = text.replace('\'', "'\\''");
        out.push_str(&format!("__native_{name}='{quoted}'\n"));
        for (when, at) in [("pre", "before"), ("post", "after")] {
            out.push_str(&format!("{when}_{name}() {{\n    /usr/bin/bash -c \"$__native_{name}\" {name} {at} \"$@\"\n}}\n"));
        }
    }
    Some(out)
}

impl PkgFile {
    pub fn read(path: &Path) -> Result<PkgFile> {
        let layout = Layout;
        let mut scripts: Vec<(String, String)> = vec![];
        let mut info = None;
        let mut install_mtime = None;
        let mut entries = vec![];
        for e in archive(path)?.entries()? {
            let mut e = e?;
            let name = e.path()?.to_string_lossy().to_string();
            if let Some(file) = layout.path(&name) {
                let mut en = entry(&e, file)?;
                if let Kind::Hardlink(to) = &en.kind {
                    en.kind = Kind::Hardlink(layout.target(to));
                }
                entries.push(en);
                continue;
            }
            match name.trim_start_matches("./") {
                "package.toml" => {
                    let mut s = String::new();
                    e.read_to_string(&mut s)?;
                    info = Some(parse_package_toml(&s).with_context(|| path.display().to_string())?);
                }
                n @ ("scripts/install" | "scripts/upgrade" | "scripts/remove") => {
                    let mut s = String::new();
                    e.read_to_string(&mut s)?;
                    install_mtime = e.header().mtime().ok();
                    scripts.push((n["scripts/".len()..].to_string(), s));
                }
                _ => {}
            }
        }
        let install = functions(&scripts);
        let Some(mut info) = info else { bail!("{}: no package.toml", path.display()) };
        info.files = entries.iter().map(|e| e.path.clone()).collect();
        Ok(PkgFile { info, install, install_mtime, entries })
    }
}

fn entry<R: Read>(e: &tar::Entry<R>, mut path: String) -> Result<Entry> {
    let kind = match e.header().entry_type() {
        tar::EntryType::Directory => Kind::Dir,
        tar::EntryType::Symlink => Kind::Symlink(link(e)?),
        tar::EntryType::Link => Kind::Hardlink(link(e)?),
        tar::EntryType::Regular | tar::EntryType::Continuous => Kind::File,
        t => bail!("{path}: unsupported entry type {t:?}"),
    };
    if kind == Kind::Dir && !path.ends_with('/') {
        path.push('/');
    }
    Ok(Entry { path, kind })
}

fn link<R: Read>(e: &tar::Entry<R>) -> Result<String> {
    Ok(e.link_name()?.context("link without a target")?.to_string_lossy().to_string())
}

#[cfg(test)]
pub mod tests {
    use super::*;
    use std::path::PathBuf;

    /// One file in a test package: path, contents (None for a directory).
    pub type TestFile<'a> = (&'a str, Option<&'a [u8]>);

    /// Build a .native.tar.zst in `dir`, the way package-build lays one out.
    pub fn make_pkg(dir: &Path, name: &str, ver: &str, more: &str, scripts: &[(&str, &str)], files: &[TestFile]) -> PathBuf {
        let toml = format!("format = 1\nname = \"{name}\"\nversion = \"{ver}\"\n{more}");
        let mut own: Vec<(&str, &str)> = vec![("package.toml", &toml)];
        own.extend(scripts);
        let prefix = "files/";
        let path = dir.join(format!("{name}-{ver}-x86_64.native.tar.zst"));
        let out = std::fs::File::create(&path).unwrap();
        let mut b = tar::Builder::new(zstd::Encoder::new(out, 3).unwrap().auto_finish());
        let mut add = |p: &str, data: Option<&[u8]>| {
            let mut h = tar::Header::new_gnu();
            h.set_uid(0);
            h.set_gid(0);
            h.set_mtime(1_700_000_000);
            match data {
                // Test shorthand: "=>target" is a hard link to target.
                Some(d) if d.starts_with(b"=>") => {
                    h.set_entry_type(tar::EntryType::Link);
                    h.set_size(0);
                    h.set_mode(0o644);
                    b.append_link(&mut h, p, std::str::from_utf8(&d[2..]).unwrap().replace("=>", "")).unwrap();
                }
                Some(d) => {
                    h.set_entry_type(tar::EntryType::Regular);
                    h.set_size(d.len() as u64);
                    h.set_mode(0o644);
                    h.set_cksum();
                    b.append_data(&mut h, p, d).unwrap();
                }
                None => {
                    h.set_entry_type(tar::EntryType::Directory);
                    h.set_size(0);
                    h.set_mode(0o755);
                    h.set_cksum();
                    b.append_data(&mut h, p, std::io::empty()).unwrap();
                }
            }
        };
        for (p, d) in &own {
            add(p, Some(d.as_bytes()));
        }
        for (p, d) in files {
            // A hard link's target is under the prefix too.
            let linked = d.filter(|d| d.starts_with(b"=>")).map(|d| format!("=>{prefix}{}", std::str::from_utf8(&d[2..]).unwrap()).into_bytes());
            add(&format!("{prefix}{p}"), linked.as_deref().or(*d));
        }
        b.into_inner().unwrap();
        path
    }

    #[test]
    fn reads_a_package() {
        let dir = std::env::temp_dir().join(format!("native-pkgfile-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let p = make_pkg(
            &dir,
            "hello",
            "1.0-1",
            "description = \"says hello\"\ndepends = [\"glibc\"]\noptional = [\"x: y\"]\nbackup = [\"etc/hello.conf\"]\nsize = 42\n[build]\ndate = 7\n[contents]\nfiles = []\n",
            &[("scripts/install", "#!/bin/bash\necho \"it's $1\"\n")],
            &[("etc/", None), ("etc/hello.conf", Some(b"greeting=hi\n")), ("usr/", None), ("usr/bin/", None), ("usr/bin/hello", Some(b"hi")), ("usr/bin/hi", Some(b"=>usr/bin/hello"))],
        );
        let f = PkgFile::read(&p).unwrap();
        assert_eq!((f.info.name.as_str(), f.info.version.as_str(), f.info.size, f.info.build_date), ("hello", "1.0-1", 42, 7));
        assert_eq!(f.info.depends, ["glibc"]);
        assert_eq!(f.info.optdepends, ["x: y"]);
        assert_eq!(f.info.backup[0].0, "etc/hello.conf");
        assert_eq!(f.info.files, ["etc/", "etc/hello.conf", "usr/", "usr/bin/", "usr/bin/hello", "usr/bin/hi"]);
        assert_eq!(f.entries[5].kind, Kind::Hardlink("usr/bin/hello".into()));
        // The script runs as the function the rest of native calls.
        let script = dir.join("s");
        std::fs::write(&script, f.install.unwrap()).unwrap();
        let out = std::process::Command::new("bash").arg("-c").arg(". \"$0\"; post_install 2.0; declare -F pre_upgrade || echo none").arg(&script).output().unwrap();
        assert_eq!(String::from_utf8_lossy(&out.stdout), "it's after\nnone\n");
        let _ = std::fs::remove_dir_all(&dir);
    }
}
