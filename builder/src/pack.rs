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

const CAPABILITY: &std::ffi::CStr = c"security.capability";

/// A program's file capabilities, as the filesystem keeps them.
fn capabilities(f: &Path) -> Option<Vec<u8>> {
    use std::os::unix::ffi::OsStrExt;
    let p = std::ffi::CString::new(f.as_os_str().as_bytes()).ok()?;
    let mut val = vec![0u8; 64];
    let n = unsafe { libc::lgetxattr(p.as_ptr(), CAPABILITY.as_ptr(), val.as_mut_ptr().cast(), val.len()) };
    (n > 0).then(|| val[..n as usize].to_vec())
}

fn set_capabilities(f: &Path, caps: &[u8]) {
    use std::os::unix::ffi::OsStrExt;
    if let Ok(p) = std::ffi::CString::new(f.as_os_str().as_bytes()) {
        unsafe { libc::lsetxattr(p.as_ptr(), CAPABILITY.as_ptr(), caps.as_ptr().cast(), caps.len(), 0) };
    }
}

/// strip into a copy, then the copy's bytes into the file itself: its
/// owner, mode and hard links stay as they are.
fn strip_one(f: &Path, args: &[&str]) {
    let tmp = f.with_file_name(format!(".{}.strip", name_of(f)));
    if Command::new("strip").args(args).arg(f).arg("-o").arg(&tmp).stderr(Stdio::null()).status().is_ok_and(|x| x.success())
        && let Ok(bytes) = std::fs::read(&tmp)
    {
        // Writing to a file takes its setuid and setgid bits and its
        // capabilities away: put them back.
        let mode = f.symlink_metadata().map(|m| m.permissions().mode() & 0o7777).ok();
        let caps = capabilities(f);
        let _ = std::fs::write(f, bytes);
        if let Some(mode) = mode.filter(|m| m & 0o6000 != 0) {
            let _ = std::fs::set_permissions(f, std::fs::Permissions::from_mode(mode));
        }
        if let Some(caps) = caps {
            set_capabilities(f, &caps);
        }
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
        if self.settings.format == "native" {
            toml_hooks(self.dir)?;
        }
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
        if self.settings.format == "native" {
            return self.pack_native(size, &all);
        }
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

    /// The package as a .native.tar.zst: package.toml (what it is, how it
    /// was built, every file), scripts/ and the files under files/.
    fn pack_native(&self, size: u64, all: &[PathBuf]) -> Result<PathBuf> {
        use toml::Value;
        let m = self.meta;
        let text = |v: &str| Value::String(v.to_string());
        let words = |v: Vec<String>| Value::Array(v.into_iter().map(Value::String).collect());
        let list = |key: &str| words(m.all(key).iter().map(|v| v.to_string()).collect());
        let squeezed = |v: &str| v.split_whitespace().collect::<Vec<_>>().join(" ");
        let mut t = toml::Table::new();
        t.insert("format".into(), Value::Integer(1));
        t.insert("name".into(), text(self.name));
        t.insert("base".into(), text(self.base));
        t.insert("version".into(), text(&m.version()));
        t.insert("description".into(), text(&squeezed(m.one("pkgdesc"))));
        t.insert("url".into(), text(m.one("url")));
        t.insert("arch".into(), text(m.arch(self.arch)));
        t.insert("size".into(), Value::Integer(size as i64));
        t.insert("licenses".into(), list("license"));
        t.insert("groups".into(), list("groups"));
        t.insert("depends".into(), words(lib_depends(&m.all("depends"), all)));
        t.insert("optional".into(), words(m.all("optdepends").iter().map(|v| squeezed(v)).collect()));
        t.insert("provides".into(), words(lib_provides(self.dir, &m.all("provides"), all)));
        t.insert("conflicts".into(), list("conflicts"));
        t.insert("replaces".into(), list("replaces"));
        t.insert("backup".into(), list("backup"));
        let mut b = toml::Table::new();
        let sum = says(Command::new("sha256sum").arg(self.build_file));
        b.insert("date".into(), Value::Integer(self.epoch as i64));
        b.insert("packager".into(), text(&self.settings.packager));
        b.insert("tool".into(), text("package-build"));
        b.insert("tool_version".into(), text(env!("CARGO_PKG_VERSION")));
        b.insert("build_file_sha256".into(), text(sum.split_whitespace().next().unwrap_or("")));
        b.insert("options".into(), words(self.settings.options.clone()));
        b.insert("make_depends".into(), list("makedepends"));
        b.insert("check_depends".into(), list("checkdepends"));
        let installed = says(Command::new("native").args(["list", "--buildinfo"]));
        b.insert("installed".into(), words(installed.lines().map(|l| l.split_whitespace().collect::<Vec<_>>().join("-")).collect()));
        t.insert("build".into(), Value::Table(b));
        let mut toml = format!("# Made by package-build {}\n{}", env!("CARGO_PKG_VERSION"), toml::to_string(&t)?);

        toml.push_str("\n[contents]\nfiles = [\n");
        let mut names = vec!["package.toml".to_string()];
        let mut payload = vec!["files".to_string()];
        for f in all {
            let rel = f.strip_prefix(self.dir).unwrap().to_string_lossy().to_string();
            let md = f.symlink_metadata()?;
            let mut line = format!("  {{ path = {}", text(&rel));
            if md.is_dir() {
                line.push_str(", dir = true");
            } else if md.file_type().is_symlink() {
                line.push_str(&format!(", link = {}", text(&std::fs::read_link(f)?.to_string_lossy())));
            } else if md.is_file() {
                line.push_str(&format!(", size = {}, sha256 = \"{}\"", md.len(), sha256(f)?));
            } else {
                bail!("{rel}: a package holds files, directories and links only");
            }
            if !md.file_type().is_symlink() {
                line.push_str(&format!(", mode = \"{:o}\"", md.mode() & 0o7777));
            }
            if md.uid() != 0 || md.gid() != 0 {
                line.push_str(&format!(", uid = {}, gid = {}", md.uid(), md.gid()));
            }
            toml.push_str(&line);
            toml.push_str(" },\n");
            payload.push(format!("files/{rel}"));
        }
        toml.push_str("]\n");

        // Beside the files while the archive is made: package.toml, scripts/, files/.
        let stage = self.dir.with_file_name(format!("{}.stage", self.name));
        let _ = std::fs::remove_dir_all(&stage);
        std::fs::create_dir_all(&stage)?;
        std::fs::write(stage.join("package.toml"), toml)?;
        let file = m.one("install");
        if !file.is_empty() {
            let body = std::fs::read_to_string(self.start.join(file)).with_context(|| format!("adding the install file {file}"))?;
            let defines = |f: &str| body.lines().any(|l| l.trim_start().strip_prefix(f).is_some_and(|r| r.trim_start().starts_with('(')));
            for (script, before, after) in [("install", "pre_install", "post_install"), ("upgrade", "pre_upgrade", "post_upgrade"), ("remove", "pre_remove", "post_remove")] {
                if !defines(before) && !defines(after) {
                    continue;
                }
                if names.len() == 1 {
                    std::fs::create_dir(stage.join("scripts"))?;
                    names.push("scripts".into());
                }
                // $1: before or after the files change; $2: the version; $3: the version it replaces.
                let run = format!("#!/bin/bash\n{body}\ncase $1 in\n    before) declare -F {before} >/dev/null && {before} \"$2\" \"$3\" ;;\n    after) declare -F {after} >/dev/null && {after} \"$2\" \"$3\" ;;\nesac\nexit 0\n");
                let to = stage.join("scripts").join(script);
                std::fs::write(&to, run)?;
                std::fs::set_permissions(&to, std::fs::Permissions::from_mode(0o755))?;
                names.push(format!("scripts/{script}"));
            }
        }
        let file = m.one("changelog");
        if !file.is_empty() {
            std::fs::copy(self.start.join(file), stage.join("changelog")).with_context(|| format!("adding the changelog file {file}"))?;
            names.push("changelog".into());
        }
        names.extend(payload);
        std::fs::rename(self.dir, stage.join("files"))?;
        let made = (|| -> Result<PathBuf> {
            let stamp = format!("@{}", self.epoch);
            if !Command::new("find").args([".", "-exec", "touch", "-h", "-d", &stamp, "{}", "+"]).current_dir(&stage).env("LANG", "C").status()?.success() {
                bail!("the package file couldn't be made");
            }
            std::fs::create_dir_all(self.out)?;
            let file = self.out.join(format!("{}-{}-{}.native.tar.zst", self.name, m.version(), m.arch(self.arch)));
            let _ = std::fs::remove_file(&file);
            use std::io::Write;
            let cmd = format!(
                "set -o pipefail; bsdtar --no-fflags --no-read-sparse -cnf - --null --files-from - | zstd -q -c {}-{} -T{} - > '{}'",
                if self.settings.compress_level > 19 { "--ultra " } else { "" },
                self.settings.compress_level,
                self.settings.compress_threads,
                file.display().to_string().replace('\'', "'\\''")
            );
            let mut child = Command::new("sh").args(["-c", &cmd]).current_dir(&stage).env("LANG", "C").stdin(Stdio::piped()).spawn()?;
            child.stdin.take().unwrap().write_all((names.join("\0") + "\0").as_bytes())?;
            if !child.wait()?.success() {
                bail!("the package file couldn't be made");
            }
            Ok(file)
        })();
        std::fs::rename(stage.join("files"), self.dir)?;
        let _ = std::fs::remove_dir_all(&stage);
        made
    }
}

/// Words as a shell would split them: quotes group, a backslash keeps the next character.
fn split_words(s: &str) -> Vec<String> {
    let (mut out, mut word, mut any, mut quote) = (vec![], String::new(), false, None);
    let mut chars = s.chars();
    while let Some(c) = chars.next() {
        match (quote, c) {
            (Some(q), c) if c == q => quote = None,
            (Some('\''), c) => word.push(c),
            (_, '\\') => word.extend(chars.next()),
            (Some(_), c) => word.push(c),
            (None, '\'' | '"') => {
                quote = Some(c);
                any = true;
            }
            (None, c) if c.is_whitespace() => {
                if any || !word.is_empty() {
                    out.push(std::mem::take(&mut word));
                    any = false;
                }
            }
            (None, c) => word.push(c),
        }
    }
    if any || !word.is_empty() {
        out.push(word);
    }
    out
}

/// A hook in the alpm-hooks format as the .toml hook native reads.
pub fn hook_toml(text: &str) -> Result<String> {
    use toml::Value;
    let quoted = |v: &str| Value::String(v.to_string()).to_string();
    let list = |v: &[String]| format!("[{}]", v.iter().map(|w| quoted(w)).collect::<Vec<_>>().join(", "));
    // Each trigger: its operations, whether it is on packages, its targets.
    let mut triggers: Vec<(Vec<String>, bool, Vec<String>)> = vec![];
    let (mut description, mut when, mut run, mut needs_targets, mut abort) = (String::new(), None, vec![], false, false);
    let mut section = "";
    for line in text.lines().map(str::trim).filter(|l| !l.is_empty() && !l.starts_with('#')) {
        if line.starts_with('[') && line.ends_with(']') {
            section = &line[1..line.len() - 1];
            if section == "Trigger" {
                triggers.push((vec![], false, vec![]));
            }
            continue;
        }
        let (k, v) = line.split_once('=').map(|(k, v)| (k.trim(), v.trim())).unwrap_or((line, ""));
        match (section, k) {
            ("Trigger", "Operation") => triggers.last_mut().unwrap().0.push(v.to_lowercase()),
            ("Trigger", "Type") => triggers.last_mut().unwrap().1 = v == "Package",
            ("Trigger", "Target") => triggers.last_mut().unwrap().2.push(v.to_string()),
            ("Action", "Description") => description = v.to_string(),
            ("Action", "When") => when = Some(if v == "PreTransaction" { "before" } else { "after" }),
            ("Action", "Exec") => run = split_words(v),
            ("Action", "AbortOnFail") => abort = true,
            ("Action", "NeedsTargets") => needs_targets = true,
            ("Action", "Depends") => {}
            _ => bail!("unexpected {k} in [{section}]"),
        }
    }
    let Some(when) = when else { bail!("no When") };
    if run.is_empty() || triggers.is_empty() {
        bail!("needs a [Trigger] and an Exec");
    }
    let mut out = format!("description = {}\nwhen = {}\nrun = {}\n", quoted(&description), quoted(when), list(&run));
    if needs_targets {
        out.push_str("needs_targets = true\n");
    }
    if abort {
        out.push_str("abort_on_fail = true\n");
    }
    for (ops, packages, targets) in triggers {
        out.push_str(&format!("\n[[trigger]]\non = {}\n{} = {}\n", list(&ops), if packages { "packages" } else { "paths" }, list(&targets)));
    }
    Ok(out)
}

/// The package's hooks in the alpm-hooks format (usr/share/libalpm/hooks/*.hook)
/// become .toml hooks in usr/share/native/hooks.
fn toml_hooks(dir: &Path) -> Result<()> {
    let old = dir.join("usr/share/libalpm/hooks");
    let Ok(rd) = std::fs::read_dir(&old) else { return Ok(()) };
    let new = dir.join("usr/share/native/hooks");
    for e in rd.flatten() {
        let name = e.file_name().to_string_lossy().to_string();
        let Some(stem) = name.strip_suffix(".hook") else { continue };
        if e.path().symlink_metadata()?.file_type().is_symlink() {
            continue;
        }
        let toml = hook_toml(&std::fs::read_to_string(e.path())?).with_context(|| format!("the hook {name}"))?;
        std::fs::create_dir_all(&new)?;
        let to = new.join(format!("{stem}.toml"));
        std::fs::write(&to, toml)?;
        std::fs::set_permissions(&to, std::fs::Permissions::from_mode(0o644))?;
        std::fs::remove_file(e.path())?;
    }
    // Left empty, the older directories go.
    for d in [old.clone(), old.parent().unwrap().to_path_buf()] {
        let _ = std::fs::remove_dir(d);
    }
    Ok(())
}

fn sha256(file: &Path) -> Result<String> {
    use sha2::Digest;
    let mut h = sha2::Sha256::new();
    std::io::copy(&mut std::fs::File::open(file)?, &mut h)?;
    Ok(h.finalize().iter().map(|b| format!("{b:02x}")).collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_hook_becomes_toml() {
        assert_eq!(split_words(r#"/bin/sh -c 'a "b" c' "" x\ y"#), ["/bin/sh", "-c", "a \"b\" c", "", "x y"]);
        let t = hook_toml("[Trigger]\nType = Path\nOperation = Install\nOperation = Remove\nTarget = usr/share/fonts/*\n\n[Action]\nDescription = Fonts\nWhen = PostTransaction\nExec = /usr/bin/fc-cache -s\nNeedsTargets\n").unwrap();
        assert_eq!(t, "description = \"Fonts\"\nwhen = \"after\"\nrun = [\"/usr/bin/fc-cache\", \"-s\"]\nneeds_targets = true\n\n[[trigger]]\non = [\"install\", \"remove\"]\npaths = [\"usr/share/fonts/*\"]\n");
        assert!(t.parse::<toml::Table>().is_ok());
        assert!(hook_toml("[Action]\nExec = x\n").is_err());
    }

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
