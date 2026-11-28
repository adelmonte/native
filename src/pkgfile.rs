//! Reading package files (.pkg.tar.zst): metadata from .PKGINFO, the install
//! script, and the files they hold.

use crate::pkginfo::Package;
use anyhow::{Context, Result, bail};
use std::io::Read;
use std::path::Path;

/// A package file, read without extracting it.
pub struct PkgFile {
    pub info: Package,
    /// The .INSTALL script, if the package has one.
    pub install: Option<String>,
    pub install_mtime: Option<u64>,
    /// The .MTREE (gzipped), which pacman keeps to check files against.
    pub mtree: Option<Vec<u8>>,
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
        [0x1f, 0x8b, _, _] => Box::new(flate2::read::GzDecoder::new(f)),
        _ => bail!("{}: not a zstd or gzip package", path.display()),
    };
    Ok(tar::Archive::new(r))
}

impl PkgFile {
    pub fn read(path: &Path) -> Result<PkgFile> {
        let mut info = None;
        let mut install = None;
        let mut install_mtime = None;
        let mut mtree = None;
        let mut entries = vec![];
        for e in archive(path)?.entries()? {
            let mut e = e?;
            let name = e.path()?.to_string_lossy().to_string();
            match name.as_str() {
                ".PKGINFO" => {
                    let mut s = String::new();
                    e.read_to_string(&mut s)?;
                    info = Some(parse_pkginfo(&s));
                }
                ".INSTALL" => {
                    let mut s = String::new();
                    e.read_to_string(&mut s)?;
                    install = Some(s);
                    install_mtime = e.header().mtime().ok();
                }
                ".MTREE" => {
                    let mut b = vec![];
                    e.read_to_end(&mut b)?;
                    mtree = Some(b);
                }
                n if n.starts_with('.') && !n.contains('/') => {}
                _ => entries.push(entry(&e, name)?),
            }
        }
        let Some(mut info) = info else { bail!("{}: no .PKGINFO", path.display()) };
        info.files = entries.iter().map(|e| e.path.clone()).collect();
        Ok(PkgFile { info, install, install_mtime, mtree, entries })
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

/// .PKGINFO: `key = value` lines, repeated keys for lists.
pub fn parse_pkginfo(text: &str) -> Package {
    let mut p = Package { explicit: true, ..Default::default() };
    for line in text.lines() {
        let Some((k, v)) = line.split_once(" = ") else { continue };
        let v = v.trim().to_string();
        match k.trim() {
            "pkgname" => p.name = v,
            "pkgbase" => p.base = v,
            "pkgver" => p.version = v,
            "pkgdesc" => p.description = v,
            "url" => p.url = v,
            "builddate" => p.build_date = v.parse().unwrap_or(0),
            "packager" => p.packager = v,
            "size" => p.size = v.parse().unwrap_or(0),
            "arch" => p.arch = v,
            "license" => p.licenses.push(v),
            "group" => p.groups.push(v),
            "depend" => p.depends.push(v),
            "optdepend" => p.optdepends.push(v),
            "provides" => p.provides.push(v),
            "conflict" => p.conflicts.push(v),
            "replaces" => p.replaces.push(v),
            "backup" => p.backup.push((v, String::new())),
            _ => {}
        }
    }
    if p.base.is_empty() {
        p.base = p.name.clone();
    }
    p
}

#[cfg(test)]
pub mod tests {
    use super::*;
    use std::path::PathBuf;

    /// One file in a test package: path, contents (None for a directory).
    pub type TestFile<'a> = (&'a str, Option<&'a [u8]>);

    /// Build a .pkg.tar.zst in `dir`, the way makepkg lays one out.
    pub fn make_pkg(dir: &Path, pkginfo: &str, install: Option<&str>, files: &[TestFile]) -> PathBuf {
        let name = pkginfo.lines().find_map(|l| l.strip_prefix("pkgname = ")).unwrap();
        let ver = pkginfo.lines().find_map(|l| l.strip_prefix("pkgver = ")).unwrap();
        let path = dir.join(format!("{name}-{ver}-x86_64.pkg.tar.zst"));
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
                    b.append_link(&mut h, p, std::str::from_utf8(&d[2..]).unwrap()).unwrap();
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
        add(".PKGINFO", Some(pkginfo.as_bytes()));
        if let Some(i) = install {
            add(".INSTALL", Some(i.as_bytes()));
        }
        for (p, d) in files {
            add(p, *d);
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
            "pkgname = hello\npkgver = 1.0-1\npkgdesc = says hello\ndepend = glibc\nbackup = etc/hello.conf\nsize = 42\n",
            Some("post_install() { :; }\n"),
            &[("etc/", None), ("etc/hello.conf", Some(b"greeting=hi\n")), ("usr/", None), ("usr/bin/", None), ("usr/bin/hello", Some(b"#!/bin/sh\necho hi\n"))],
        );
        let f = PkgFile::read(&p).unwrap();
        assert_eq!(f.info.name, "hello");
        assert_eq!(f.info.version, "1.0-1");
        assert_eq!(f.info.depends, ["glibc"]);
        assert_eq!(f.info.backup[0].0, "etc/hello.conf");
        assert!(f.install.unwrap().contains("post_install"));
        assert_eq!(f.info.files, ["etc/", "etc/hello.conf", "usr/", "usr/bin/", "usr/bin/hello"]);
        assert_eq!(f.entries[4].kind, Kind::File);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
