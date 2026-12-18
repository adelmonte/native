//! From what a package function installed to a package file: the tidying
//! the options ask for, then the package's own description and the archive.
//! Runs as root over the private id range the package function ran in.

use crate::settings::Settings;
use anyhow::{Context, Result, bail};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::os::unix::fs::{MetadataExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

/// What a package says about itself, as its function left it.
pub struct Meta(Vec<(String, String)>);

impl Meta {
    pub fn read(file: &Path) -> Result<Meta> {
        let text = std::fs::read_to_string(file).with_context(|| format!("reading {}", file.display()))?;
        Ok(Meta(text.lines().filter_map(|l| l.split_once('\t')).map(|(k, v)| (k.to_string(), v.to_string())).collect()))
    }

    pub fn one(&self, key: &str) -> &str {
        self.0.iter().find(|(k, _)| k == key).map(|(_, v)| v.as_str()).unwrap_or("")
    }

    pub fn all(&self, key: &str) -> Vec<&str> {
        self.0.iter().filter(|(k, _)| k == key).map(|(_, v)| v.as_str()).collect()
    }

    pub fn version(&self) -> String {
        let (v, r) = (self.one("pkgver"), self.one("pkgrel"));
        match self.one("epoch") {
            "" | "0" => format!("{v}-{r}"),
            e => format!("{e}:{v}-{r}"),
        }
    }

    /// `any` when the package says so, else the architecture built for.
    pub fn arch<'a>(&self, built_for: &'a str) -> &'a str {
        if self.all("arch").first() == Some(&"any") { "any" } else { built_for }
    }
}

fn walk(dir: &Path, out: &mut Vec<PathBuf>) -> Result<()> {
    for e in std::fs::read_dir(dir)? {
        let p = e?.path();
        let is_dir = p.symlink_metadata()?.is_dir();
        out.push(p.clone());
        if is_dir {
            walk(&p, out)?;
        }
    }
    Ok(())
}

/// Everything under `dir`, directories included, sorted by path.
fn files(dir: &Path) -> Result<Vec<PathBuf>> {
    let mut out = vec![];
    walk(dir, &mut out)?;
    out.sort();
    Ok(out)
}

fn name_of(p: &Path) -> String {
    p.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default()
}

/// Remove and change what the options say, in `dir` (a package's files).
pub fn tidy(dir: &Path, s: &Settings, own: &[&str]) -> Result<()> {
    let on = |name: &str| s.on(own, name);
    if !on("docs") {
        for d in &s.doc_dirs {
            let _ = std::fs::remove_dir_all(dir.join(d));
        }
    }
    for f in files(dir)? {
        let Ok(meta) = f.symlink_metadata() else { continue };
        if meta.is_dir() {
            continue;
        }
        let name = name_of(&f);
        let gone = (!on("libtool") && name.ends_with(".la"))
            || (!on("staticlibs") && name.ends_with(".a") && f.with_extension("so").symlink_metadata().is_ok())
            || (on("purge") && s.purge.iter().any(|t| if t.contains('/') { f == dir.join(t) } else { glob(t, &name) }));
        if gone {
            std::fs::remove_file(&f)?;
        }
    }
    if on("strip") {
        strip(dir, s)?;
    }
    if on("zipman") {
        zipman(dir, s)?;
    }
    if !on("emptydirs") {
        let mut dirs: Vec<PathBuf> = files(dir)?.into_iter().filter(|p| p.symlink_metadata().is_ok_and(|m| m.is_dir())).collect();
        // Deepest first, so a directory left empty by its children goes too.
        dirs.reverse();
        for d in dirs {
            let _ = std::fs::remove_dir(d);
        }
    }
    Ok(())
}

/// `*` at either end of a file name pattern.
fn glob(pattern: &str, name: &str) -> bool {
    match (pattern.strip_prefix('*'), pattern.strip_suffix('*')) {
        (Some(end), _) => name.ends_with(end),
        (_, Some(start)) => name.starts_with(start),
        _ => pattern == name,
    }
}

fn says(cmd: &mut Command) -> String {
    cmd.env("LC_ALL", "C").stderr(Stdio::null()).output().map(|o| String::from_utf8_lossy(&o.stdout).to_string()).unwrap_or_default()
}

/// How one file is stripped: strip's arguments, and whether it's an object
/// or static library (those lose their LTO sections too). None: left alone.
fn strip_flags<'a>(f: &Path, s: &'a Settings) -> Option<(&'a str, bool)> {
    let mut magic = [0u8; 8];
    {
        use std::io::Read;
        std::fs::File::open(f).ok()?.read_exact(&mut magic).ok()?;
    }
    if &magic[..4] != b"\x7fELF" && &magic != b"!<arch>\n" {
        return None;
    }
    let path = f.to_string_lossy();
    if path.contains("/guile/") && path.ends_with(".go") {
        return None;
    }
    let head = says(Command::new("readelf").arg("-h").arg(f));
    if head.contains("DYN (Shared object file)") || head.contains("DYN (Position-Independent Executable file)") {
        Some((&s.strip_shared, false))
    } else if head.contains("EXEC (Executable file)") {
        let dynamic = says(Command::new("readelf").args(["-x", ".dynamic"]).arg(f));
        Some((if dynamic.trim().is_empty() { &s.strip_static } else { &s.strip_binaries }, false))
    } else if head.contains("REL (Relocatable file)") {
        if path.ends_with(".o") || Command::new("ar").arg("t").arg(f).stdout(Stdio::null()).stderr(Stdio::null()).status().is_ok_and(|x| x.success()) {
            Some((&s.strip_static, true))
        } else if path.ends_with(".ko") {
            Some((&s.strip_shared, false))
        } else {
            None
        }
    } else {
        None
    }
}

/// strip into a copy, then the copy's bytes into the file itself: its
/// owner, mode and hard links stay as they are.
fn strip_one(f: &Path, args: &[&str]) {
    let tmp = f.with_file_name(format!(".{}.strip", name_of(f)));
    if Command::new("strip").args(args).arg(f).arg("-o").arg(&tmp).stderr(Stdio::null()).status().is_ok_and(|x| x.success())
        && let Ok(bytes) = std::fs::read(&tmp)
    {
        let _ = std::fs::write(f, bytes);
    }
    let _ = std::fs::remove_file(&tmp);
}

fn strip(dir: &Path, s: &Settings) -> Result<()> {
    let mut seen = HashSet::new();
    let todo: Vec<PathBuf> = files(dir)?
        .into_iter()
        .filter(|f| f.symlink_metadata().is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o200 != 0 && seen.insert(m.ino())))
        .collect();
    let jobs = std::thread::available_parallelism().map(|n| n.get()).unwrap_or(1);
    let next = std::sync::atomic::AtomicUsize::new(0);
    std::thread::scope(|scope| {
        for _ in 0..jobs {
            scope.spawn(|| {
                loop {
                    let Some(f) = todo.get(next.fetch_add(1, std::sync::atomic::Ordering::Relaxed)) else { break };
                    if let Some((flags, object)) = strip_flags(f, s) {
                        strip_one(f, &flags.split_whitespace().collect::<Vec<_>>());
                        if object {
                            strip_one(f, &["-R", ".gnu.lto_*", "-R", ".gnu.debuglto_*", "-N", "__gnu_lto_v1"]);
                        }
                    }
                }
            });
        }
    });
    Ok(())
}

/// gzip every man and info page; links to a page follow it to its new name.
fn zipman(dir: &Path, s: &Settings) -> Result<()> {
    let mut first: HashMap<u64, PathBuf> = HashMap::new();
    for d in &s.man_dirs {
        let top = dir.join(d);
        if !top.is_dir() {
            continue;
        }
        let all = files(&top)?;
        let zipped = |p: &Path| matches!(p.extension().and_then(|e| e.to_str()), Some("gz" | "bz2"));
        let pages: Vec<&PathBuf> = all.iter().filter(|p| p.symlink_metadata().is_ok_and(|m| m.is_file()) && !zipped(p)).collect();
        for link in all.iter().filter(|p| p.symlink_metadata().is_ok_and(|m| m.file_type().is_symlink())) {
            let Ok(to) = link.canonicalize() else { continue };
            let Some(page) = pages.iter().find(|p| p.canonicalize().is_ok_and(|c| c == to)) else { continue };
            let target = if page.parent() == link.parent() { format!("{}.gz", name_of(page)) } else { format!("/{}.gz", page.strip_prefix(dir)?.display()) };
            std::fs::remove_file(link)?;
            let new = link.with_file_name(format!("{}.gz", name_of(link)));
            let _ = std::fs::remove_file(&new);
            std::os::unix::fs::symlink(target, new)?;
        }
        for page in pages {
            let inode = page.symlink_metadata()?.ino();
            let gz = |p: &Path| p.with_file_name(format!("{}.gz", name_of(p)));
            match first.get(&inode) {
                None => {
                    if !Command::new("gzip").args(["-9", "-n", "-f"]).arg(page).status()?.success() {
                        bail!("{} couldn't be compressed", page.display());
                    }
                    first.insert(inode, page.clone());
                }
                // Another name of a page already done: the same again, as a hard link.
                Some(done) => {
                    std::fs::remove_file(page)?;
                    std::fs::hard_link(gz(done), gz(page))?;
                    std::fs::set_permissions(gz(page), std::fs::Permissions::from_mode(0o644))?;
                }
            }
        }
    }
    Ok(())
}

fn elf_class(f: &Path) -> Option<&'static str> {
    let head = says(Command::new("readelf").arg("-h").arg(f));
    if head.contains("ELF64") { Some("64") } else if head.contains("ELF32") { Some("32") } else { None }
}

fn bracketed<'a>(text: &'a str, label: &str) -> Vec<&'a str> {
    text.lines().filter(|l| l.contains(label)).filter_map(|l| Some(&l[l.find('[')? + 1..l.rfind(']')?])).collect()
}

/// `libx.so` in provides becomes `libx.so=<version>-<64|32>`, from the
/// library the package ships.
fn lib_provides(dir: &Path, provides: &[&str], all: &[PathBuf]) -> Vec<String> {
    let mut out = vec![];
    for p in provides {
        let mut found = vec![];
        if p.ends_with(".so") {
            for f in all.iter().filter(|f| name_of(f).starts_with(p) && f.symlink_metadata().is_ok_and(|m| m.is_file())) {
                if !says(Command::new("readelf").arg("-h").arg(f)).contains("DYN (Shared object file)") {
                    continue;
                }
                let dynamic = says(Command::new("readelf").arg("-d").arg(f));
                let Some(soname) = bracketed(&dynamic, "Library soname:").first().copied() else { continue };
                let version = soname.rsplit_once(".so.").map(|(_, v)| v).unwrap_or(soname);
                found.push(format!("{p}={version}-{}", elf_class(f).unwrap_or("64")));
            }
        }
        let _ = dir;
        if found.is_empty() { out.push(p.to_string()) } else { out.extend(found) }
    }
    out
}

/// `libx.so` in depends becomes `libx.so=<version>-<64|32>`, from what the
/// package's programs are linked against.
fn lib_depends(depends: &[&str], all: &[PathBuf]) -> Vec<String> {
    if !depends.iter().any(|d| d.ends_with(".so")) {
        return depends.iter().map(|d| d.to_string()).collect();
    }
    let mut needed: BTreeMap<String, Vec<String>> = BTreeMap::new();
    for f in all.iter().filter(|f| f.symlink_metadata().is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o100 != 0)) {
        let Some(class) = elf_class(f) else { continue };
        for lib in bracketed(&says(Command::new("readelf").arg("-d").arg(f)), "Shared library:") {
            let (base, version) = match lib.find(".so") {
                Some(i) if lib[i + 3..].is_empty() || lib[i + 3..].starts_with('.') => (&lib[..i + 3], lib[i + 3..].trim_start_matches('.')),
                _ => continue,
            };
            let version = if version.is_empty() { lib } else { version };
            let tag = format!("{version}-{class}");
            let have = needed.entry(base.to_string()).or_default();
            if !have.contains(&tag) {
                have.push(tag);
            }
        }
    }
    let mut out = vec![];
    for d in depends {
        match needed.get(*d) {
            Some(tags) if d.ends_with(".so") => out.extend(tags.iter().map(|t| format!("{d}={t}"))),
            _ => out.push(d.to_string()),
        }
    }
    out
}

pub struct Pack<'a> {
    pub name: &'a str,
    pub base: &'a str,
    pub split: bool,
    pub meta: &'a Meta,
    pub arch: &'a str,
    /// The package's files.
    pub dir: &'a Path,
    /// The directory of the build file (install scripts are beside it).
    pub start: &'a Path,
    pub build_file: &'a Path,
    pub work: &'a Path,
    pub out: &'a Path,
    pub settings: &'a Settings,
    pub epoch: u64,
}

impl Pack<'_> {
    /// Write the package's description into its files and make the archive.
    /// Returns the package file.
    pub fn pack(&self) -> Result<PathBuf> {
        let all = files(self.dir)?;
        let mut size = 0u64;
        let mut seen = HashSet::new();
        for f in &all {
            let m = f.symlink_metadata()?;
            if m.is_file() && seen.insert(m.ino()) {
                size += m.len();
            }
        }
        let m = self.meta;
        let mut info = format!("# Generated by package-build {}\n", env!("CARGO_PKG_VERSION"));
        let mut kv = |key: &str, values: &[String]| {
            for v in values {
                info.push_str(&format!("{key} = {v}\n"));
            }
        };
        let list = |key: &str| -> Vec<String> { m.all(key).iter().map(|v| v.to_string()).collect() };
        let squeezed = |v: &str| v.split_whitespace().collect::<Vec<_>>().join(" ");
        kv("pkgname", &[self.name.to_string()]);
        kv("pkgbase", &[self.base.to_string()]);
        kv("xdata", &[format!("pkgtype={}", if self.split { "split" } else { "pkg" })]);
        kv("pkgver", &[m.version()]);
        kv("pkgdesc", &[squeezed(m.one("pkgdesc"))]);
        kv("url", &[m.one("url").to_string()]);
        kv("builddate", &[self.epoch.to_string()]);
        kv("packager", &[self.settings.packager.clone()]);
        kv("size", &[size.to_string()]);
        kv("arch", &[m.arch(self.arch).to_string()]);
        kv("license", &list("license"));
        kv("replaces", &list("replaces"));
        kv("group", &list("groups"));
        kv("conflict", &list("conflicts"));
        kv("provides", &lib_provides(self.dir, &m.all("provides"), &all));
        kv("backup", &list("backup"));
        kv("depend", &lib_depends(&m.all("depends"), &all));
        kv("optdepend", &m.all("optdepends").iter().map(|v| squeezed(v)).collect::<Vec<_>>());
        kv("makedepend", &list("makedepends"));
        kv("checkdepend", &list("checkdepends"));
        std::fs::write(self.dir.join(".PKGINFO"), info)?;

        let mut build = String::new();
        let mut kv = |key: &str, values: &[String]| {
            for v in values {
                build.push_str(&format!("{key} = {v}\n"));
            }
        };
        let sum = says(Command::new("sha256sum").arg(self.build_file));
        kv("format", &["2".into()]);
        kv("pkgname", &[self.name.to_string()]);
        kv("pkgbase", &[self.base.to_string()]);
        kv("pkgver", &[m.version()]);
        kv("pkgarch", &[m.arch(self.arch).to_string()]);
        kv("pkgbuild_sha256sum", &[sum.split_whitespace().next().unwrap_or("").to_string()]);
        kv("packager", &[self.settings.packager.clone()]);
        kv("builddate", &[self.epoch.to_string()]);
        kv("builddir", &[self.work.display().to_string()]);
        kv("startdir", &[self.start.display().to_string()]);
        kv("buildtool", &["package-build".into()]);
        kv("buildtoolver", &[env!("CARGO_PKG_VERSION").into()]);
        kv("options", &self.settings.options);
        // What was installed when it was built: name, version and architecture of each package.
        let installed = says(Command::new("native").args(["list", "--buildinfo"]));
        kv("installed", &installed.lines().map(|l| l.split_whitespace().collect::<Vec<_>>().join("-")).collect::<Vec<_>>());
        std::fs::write(self.dir.join(".BUILDINFO"), build)?;

        for (key, to) in [("install", ".INSTALL"), ("changelog", ".CHANGELOG")] {
            let file = m.one(key);
            if !file.is_empty() {
                std::fs::copy(self.start.join(file), self.dir.join(to)).with_context(|| format!("adding the {key} file {file}"))?;
                std::fs::set_permissions(self.dir.join(to), std::fs::Permissions::from_mode(0o644))?;
            }
        }

        // Every file dated when the build was, so the same build gives the same package.
        let stamp = format!("@{}", self.epoch);
        let run = |c: &mut Command| -> Result<()> {
            if !c.current_dir(self.dir).env("LANG", "C").status()?.success() {
                bail!("the package file couldn't be made");
            }
            Ok(())
        };
        run(Command::new("find").args([".", "-exec", "touch", "-h", "-d", &stamp, "{}", "+"]))?;
        let mut names: Vec<String> = files(self.dir)?.iter().map(|f| f.strip_prefix(self.dir).unwrap().to_string_lossy().to_string()).collect();
        names.sort();
        let listing = names.join("\0") + "\0";
        let piped = |cmd: &str, input: &str| -> Result<()> {
            use std::io::Write;
            let mut child = Command::new("sh").args(["-c", cmd]).current_dir(self.dir).env("LANG", "C").stdin(Stdio::piped()).spawn()?;
            child.stdin.take().unwrap().write_all(input.as_bytes())?;
            if !child.wait()?.success() {
                bail!("the package file couldn't be made");
            }
            Ok(())
        };
        piped("set -o pipefail; bsdtar -cnf - --format=mtree --options='!all,use-set,type,uid,gid,mode,time,size,sha256,link' --null --files-from - --exclude .MTREE | gzip -c -f -n > .MTREE", &listing)?;
        run(Command::new("touch").args(["-d", &stamp, ".MTREE"]))?;
        names.push(".MTREE".into());
        names.sort();
        std::fs::create_dir_all(self.out)?;
        let file = self.out.join(format!("{}-{}-{}.pkg.tar.zst", self.name, m.version(), m.arch(self.arch)));
        let _ = std::fs::remove_file(&file);
        piped(
            &format!(
                "set -o pipefail; bsdtar --no-fflags --no-read-sparse -cnf - --null --files-from - | zstd -q -c {}-{} -T{} - > '{}'",
                if self.settings.compress_level > 19 { "--ultra " } else { "" },
                self.settings.compress_level,
                self.settings.compress_threads,
                file.display().to_string().replace('\'', "'\\''")
            ),
            &(names.join("\0") + "\0"),
        )?;
        Ok(file)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn versions_and_patterns() {
        let m = Meta(vec![("pkgver".into(), "1.2".into()), ("pkgrel".into(), "3".into()), ("epoch".into(), "2".into()), ("arch".into(), "any".into())]);
        assert_eq!(m.version(), "2:1.2-3");
        assert_eq!(m.arch("x86_64"), "any");
        assert!(glob("*.pod", "a.pod") && glob(".packlist", ".packlist") && !glob("*.pod", "a.pm"));
        assert_eq!(bracketed(" 0x1 (SONAME)  Library soname: [libz.so.1]\n", "Library soname:"), ["libz.so.1"]);
    }

    #[test]
    fn tidies_as_the_options_say() {
        let dir = std::env::temp_dir().join(format!("package-build-tidy-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        for d in ["usr/lib", "usr/share/man/man1", "usr/share/info", "usr/share/doc/x", "usr/empty"] {
            std::fs::create_dir_all(dir.join(d)).unwrap();
        }
        for f in ["usr/lib/libx.la", "usr/lib/libx.a", "usr/lib/libx.so", "usr/lib/liby.a", "usr/share/man/man1/x.1", "usr/share/info/dir", "usr/share/doc/x/README"] {
            std::fs::write(dir.join(f), "x").unwrap();
        }
        std::os::unix::fs::symlink("x.1", dir.join("usr/share/man/man1/y.1")).unwrap();
        let s = Settings::default();
        tidy(&dir, &s, &["!emptydirs", "!strip"]).unwrap();
        let has = |f: &str| dir.join(f).symlink_metadata().is_ok();
        assert!(!has("usr/lib/libx.la") && !has("usr/lib/libx.a") && has("usr/lib/liby.a"), "a static library goes only beside its shared one");
        assert!(!has("usr/share/info/dir") && !has("usr/share/info") && !has("usr/empty"));
        assert!(has("usr/share/man/man1/x.1.gz") && !has("usr/share/man/man1/x.1"));
        assert_eq!(std::fs::read_link(dir.join("usr/share/man/man1/y.1.gz")).unwrap().to_string_lossy(), "x.1.gz");
        assert!(has("usr/share/doc/x/README"));
        tidy(&dir, &s, &["!docs", "!strip"]).unwrap();
        assert!(!has("usr/share/doc"));
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
