//! Repo databases: what a repo offers (name.db, a gzipped tar of `desc` files).

use crate::desc::parse_desc;
use crate::pkginfo::Package;
use anyhow::{Context, Result, bail};
use std::io::Read;
use std::path::Path;

/// A package a repo offers.
#[derive(Debug, Clone)]
pub struct SyncPkg {
    pub repo: String,
    pub pkg: Package,
    pub filename: String,
    pub csize: u64,
    pub sha256: String,
}

/// Read a repo database: from its parsed copy when that was made from this
/// very file, else from the file itself, leaving a parsed copy beside it
/// when the directory is writable (so `update` and `refresh` make them).
pub fn read(repo: &str, path: &Path) -> Result<Vec<SyncPkg>> {
    let stamp = stamp(path);
    let parsed = parsed_path(path);
    if let Some(stamp) = stamp
        && let Some(pkgs) = std::fs::read(&parsed).ok().and_then(|b| parsed::decode(&b, repo, stamp))
    {
        return Ok(pkgs);
    }
    let pkgs = parse(repo, path)?;
    if let Some(stamp) = stamp {
        let tmp = parsed.with_extension(format!("parsed.{}", std::process::id()));
        if std::fs::write(&tmp, parsed::encode(&pkgs, stamp)).is_ok() && std::fs::rename(&tmp, &parsed).is_err() {
            let _ = std::fs::remove_file(&tmp);
        }
    }
    Ok(pkgs)
}

fn parsed_path(db: &Path) -> std::path::PathBuf {
    let mut p = db.as_os_str().to_owned();
    p.push(".parsed");
    p.into()
}

/// The database file's size and modification time, to the nanosecond: what
/// a parsed copy must have been made from.
fn stamp(path: &Path) -> Option<(u64, i64, i64)> {
    use std::os::unix::fs::MetadataExt;
    let m = std::fs::metadata(path).ok()?;
    Some((m.size(), m.mtime(), m.mtime_nsec()))
}

/// The parsed copy's layout: a header (magic, the database's stamp, a
/// count), then each package's fields in order; strings and lists are
/// length-prefixed, numbers little-endian.
mod parsed {
    use super::SyncPkg;
    use crate::pkginfo::Package;

    const MAGIC: &[u8; 8] = b"NATVDB01";

    pub fn encode(pkgs: &[SyncPkg], (size, secs, nsecs): (u64, i64, i64)) -> Vec<u8> {
        let mut b = Vec::with_capacity(pkgs.len() * 512);
        b.extend_from_slice(MAGIC);
        b.extend_from_slice(&size.to_le_bytes());
        b.extend_from_slice(&secs.to_le_bytes());
        b.extend_from_slice(&nsecs.to_le_bytes());
        b.extend_from_slice(&(pkgs.len() as u64).to_le_bytes());
        let s = |b: &mut Vec<u8>, s: &str| {
            b.extend_from_slice(&(s.len() as u32).to_le_bytes());
            b.extend_from_slice(s.as_bytes());
        };
        let list = |b: &mut Vec<u8>, l: &[String]| {
            b.extend_from_slice(&(l.len() as u32).to_le_bytes());
            for x in l {
                s(b, x);
            }
        };
        for sp in pkgs {
            let SyncPkg { repo: _, filename, csize, sha256, pkg } = sp;
            let Package {
                name,
                version,
                base,
                description,
                url,
                arch,
                build_date,
                install_date,
                packager,
                size,
                explicit: _,
                repo: _,
                licenses,
                groups,
                depends,
                optdepends,
                provides,
                conflicts,
                replaces,
                files: _,
                backup: _,
            } = pkg;
            s(&mut b, filename);
            b.extend_from_slice(&csize.to_le_bytes());
            s(&mut b, sha256);
            for x in [name, version, base, description, url, arch] {
                s(&mut b, x);
            }
            b.extend_from_slice(&build_date.to_le_bytes());
            b.extend_from_slice(&install_date.to_le_bytes());
            s(&mut b, packager);
            b.extend_from_slice(&size.to_le_bytes());
            for l in [licenses, groups, depends, optdepends, provides, conflicts, replaces] {
                list(&mut b, l);
            }
        }
        b
    }

    struct Cur<'a>(&'a [u8]);

    impl Cur<'_> {
        fn take(&mut self, n: usize) -> Option<&[u8]> {
            if self.0.len() < n {
                return None;
            }
            let (a, rest) = self.0.split_at(n);
            self.0 = rest;
            Some(a)
        }
        fn u64(&mut self) -> Option<u64> {
            Some(u64::from_le_bytes(self.take(8)?.try_into().ok()?))
        }
        fn i64(&mut self) -> Option<i64> {
            Some(i64::from_le_bytes(self.take(8)?.try_into().ok()?))
        }
        fn u32(&mut self) -> Option<usize> {
            Some(u32::from_le_bytes(self.take(4)?.try_into().ok()?) as usize)
        }
        fn s(&mut self) -> Option<String> {
            let n = self.u32()?;
            String::from_utf8(self.take(n)?.to_vec()).ok()
        }
        fn list(&mut self) -> Option<Vec<String>> {
            let n = self.u32()?;
            (0..n).map(|_| self.s()).collect()
        }
    }

    /// The packages, if this is a parsed copy of the database with this stamp.
    pub fn decode(b: &[u8], repo: &str, (size, secs, nsecs): (u64, i64, i64)) -> Option<Vec<SyncPkg>> {
        let mut c = Cur(b);
        if c.take(8)? != MAGIC || c.u64()? != size || c.i64()? != secs || c.i64()? != nsecs {
            return None;
        }
        let n = c.u64()? as usize;
        let mut out = Vec::with_capacity(n.min(1 << 20));
        for _ in 0..n {
            let (filename, csize, sha256) = (c.s()?, c.u64()?, c.s()?);
            let (name, version, base, description, url, arch) = (c.s()?, c.s()?, c.s()?, c.s()?, c.s()?, c.s()?);
            let (build_date, install_date, packager, size) = (c.i64()?, c.i64()?, c.s()?, c.i64()?);
            let (licenses, groups, depends, optdepends, provides, conflicts, replaces) = (c.list()?, c.list()?, c.list()?, c.list()?, c.list()?, c.list()?, c.list()?);
            let pkg = Package {
                name,
                version,
                base,
                description,
                url,
                arch,
                build_date,
                install_date,
                packager,
                size,
                explicit: false,
                repo: repo.to_string(),
                licenses,
                groups,
                depends,
                optdepends,
                provides,
                conflicts,
                replaces,
                files: vec![],
                backup: vec![],
            };
            out.push(SyncPkg { repo: repo.to_string(), filename, csize, sha256, pkg });
        }
        c.0.is_empty().then_some(out)
    }
}

/// Whether a repo's list is an index.toml (text) and not a database (a gzipped tar).
pub fn is_index(path: &Path) -> bool {
    use std::io::Read;
    let mut magic = [0u8; 2];
    std::fs::File::open(path).and_then(|mut f| f.read_exact(&mut magic)).is_ok() && magic != [0x1f, 0x8b] && magic != [0x28, 0xb5]
}

/// index.toml: one `[[package]]` for each package the repo has.
pub fn parse_index(repo: &str, text: &str) -> Result<Vec<SyncPkg>> {
    let t: toml::Table = text.parse().with_context(|| format!("reading the {repo} index"))?;
    let mut out = vec![];
    for p in t.get("package").and_then(|v| v.as_array()).into_iter().flatten().filter_map(|v| v.as_table()) {
        let one = |k: &str| p.get(k).and_then(|v| v.as_str()).unwrap_or("").to_string();
        let num = |k: &str| p.get(k).and_then(|v| v.as_integer()).unwrap_or(0);
        let all = |k: &str| -> Vec<String> { p.get(k).and_then(|v| v.as_array()).map(|a| a.iter().filter_map(|v| v.as_str().map(String::from)).collect()).unwrap_or_default() };
        let mut pkg = Package {
            name: one("name"),
            version: one("version"),
            base: one("base"),
            description: one("description"),
            url: one("url"),
            arch: one("arch"),
            build_date: num("build_date"),
            packager: one("packager"),
            size: num("size"),
            repo: repo.to_string(),
            licenses: all("licenses"),
            groups: all("groups"),
            depends: all("depends"),
            optdepends: all("optional"),
            provides: all("provides"),
            conflicts: all("conflicts"),
            replaces: all("replaces"),
            ..Default::default()
        };
        if pkg.base.is_empty() {
            pkg.base = pkg.name.clone();
        }
        let (filename, sha256) = (one("file"), one("sha256"));
        if pkg.name.is_empty() || pkg.version.is_empty() || filename.is_empty() || filename.contains('/') {
            bail!("the {repo} index has a package without a name, version or file");
        }
        out.push(SyncPkg { repo: repo.to_string(), filename, csize: num("download_size") as u64, sha256, pkg });
    }
    out.sort_by(|a, b| a.pkg.name.cmp(&b.pkg.name));
    Ok(out)
}

fn parse(repo: &str, path: &Path) -> Result<Vec<SyncPkg>> {
    if is_index(path) {
        return parse_index(repo, &std::fs::read_to_string(path).with_context(|| format!("reading the {repo} index"))?);
    }
    let mut out = vec![];
    for e in crate::pkgfile::archive(path).with_context(|| format!("reading the {repo} database"))?.entries()? {
        let mut e = e?;
        let name = e.path()?.to_string_lossy().to_string();
        if !name.ends_with("/desc") {
            continue;
        }
        let mut text = String::new();
        e.read_to_string(&mut text)?;
        out.push(from_desc(repo, &text));
    }
    out.sort_by(|a, b| a.pkg.name.cmp(&b.pkg.name));
    Ok(out)
}

pub fn from_desc(repo: &str, text: &str) -> SyncPkg {
    let mut pkg = parse_desc(text);
    // A repo desc has no install reason; whether it's explicit is decided at install.
    pkg.explicit = false;
    pkg.repo = repo.to_string();
    let (mut filename, mut csize, mut sha256, mut isize) = ("", 0, "", 0);
    crate::desc::desc_lines(text, |k, v, first| match k {
        "FILENAME" if first => filename = v,
        "CSIZE" if first => csize = v.parse().unwrap_or(0),
        "SHA256SUM" if first => sha256 = v,
        "ISIZE" if first => isize = v.parse().unwrap_or(0),
        _ => {}
    });
    if pkg.size == 0 {
        pkg.size = isize;
    }
    SyncPkg { repo: repo.to_string(), filename: filename.to_string(), csize, sha256: sha256.to_string(), pkg }
}

#[cfg(test)]
pub mod tests {
    use super::*;

    #[test]
    fn reads_an_index() {
        let dir = std::env::temp_dir().join(format!("native-index-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let f = dir.join("forge.db");
        std::fs::write(&f, "format = 1\nrepo = \"forge\"\n\n[[package]]\nname = \"zed\"\nversion = \"2-1\"\nfile = \"zed-2-1-x86_64.native.tar.zst\"\nsha256 = \"ab\"\ndownload_size = 9\nsize = 20\ndepends = [\"glibc>=2\"]\n\n[[package]]\nname = \"abc\"\nversion = \"1-1\"\nfile = \"abc-1-1-any.native.tar.zst\"\n").unwrap();
        assert!(is_index(&f));
        let pkgs = read("forge", &f).unwrap();
        assert_eq!(pkgs.iter().map(|p| p.pkg.name.as_str()).collect::<Vec<_>>(), ["abc", "zed"]);
        assert_eq!((pkgs[1].csize, pkgs[1].pkg.size, pkgs[1].sha256.as_str(), pkgs[1].pkg.base.as_str()), (9, 20, "ab", "zed"));
        assert_eq!(pkgs[1].pkg.depends, ["glibc>=2"]);
        // And again from the parsed copy.
        assert_eq!(read("forge", &f).unwrap().len(), 2);
        std::fs::write(&f, "[[package]]\nname = \"x\"\nversion = \"1-1\"\nfile = \"../x\"\n").unwrap();
        assert!(read("forge", &f).is_err());
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Write a repo database holding these descs to `path`.
    pub fn make_db(path: &Path, descs: &[(&str, String)]) {
        let out = std::fs::File::create(path).unwrap();
        let mut b = tar::Builder::new(flate2::write::GzEncoder::new(out, flate2::Compression::fast()));
        for (dir, desc) in descs {
            let mut h = tar::Header::new_gnu();
            h.set_size(desc.len() as u64);
            h.set_mode(0o644);
            h.set_cksum();
            b.append_data(&mut h, format!("{dir}/desc"), desc.as_bytes()).unwrap();
        }
        b.into_inner().unwrap().finish().unwrap();
    }

    #[test]
    fn reads_a_repo() {
        let dir = std::env::temp_dir().join(format!("native-syncdb-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let db = dir.join("forge.db");
        make_db(
            &db,
            &[(
                "hello-1.0-1",
                "%FILENAME%\nhello-1.0-1-x86_64.pkg.tar.zst\n\n%NAME%\nhello\n\n%VERSION%\n1.0-1\n\n%CSIZE%\n123\n\n%ISIZE%\n456\n\n%SHA256SUM%\nabc\n\n%DEPENDS%\nglibc\n".into(),
            )],
        );
        let pkgs = read("forge", &db).unwrap();
        assert_eq!(pkgs.len(), 1);
        assert_eq!(pkgs[0].filename, "hello-1.0-1-x86_64.pkg.tar.zst");
        assert_eq!((pkgs[0].csize, pkgs[0].pkg.size), (123, 456));
        assert_eq!(pkgs[0].sha256, "abc");
        assert_eq!(pkgs[0].pkg.depends, ["glibc"]);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn parsed_copy_reads_the_same_until_the_database_changes() {
        let dir = std::env::temp_dir().join(format!("native-syncdb-parsed-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let db = dir.join("forge.db");
        let desc = |v: &str| format!("%FILENAME%\nhello-{v}-x86_64.pkg.tar.zst\n\n%NAME%\nhello\n\n%VERSION%\n{v}\n\n%DESC%\nsays hi\n\n%CSIZE%\n123\n\n%ISIZE%\n456\n\n%SHA256SUM%\nabc\n\n%BUILDDATE%\n7\n\n%DEPENDS%\nglibc\nlibfoo>=2\n\n%PROVIDES%\nhi=1\n\n%REPLACES%\nhowdy\n");
        make_db(&db, &[("hello-1.0-1", desc("1.0-1")), ("a-1-1", "%NAME%\na\n\n%VERSION%\n1-1\n".into())]);
        let first = read("forge", &db).unwrap();
        assert!(parsed_path(&db).exists());
        let again = read("forge", &db).unwrap();
        assert_eq!(format!("{first:?}"), format!("{again:?}"));
        assert_eq!(format!("{first:?}"), format!("{:?}", parse("forge", &db).unwrap()));
        make_db(&db, &[("hello-2.0-1", desc("2.0-1"))]);
        let changed = read("forge", &db).unwrap();
        assert_eq!((changed.len(), changed[0].pkg.version.as_str()), (1, "2.0-1"));
        let _ = std::fs::remove_dir_all(&dir);
    }
}
