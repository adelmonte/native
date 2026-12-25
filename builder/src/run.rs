//! Running a build: the sources laid out in the work directory, then the
//! build file's functions, each in a sandbox.

use crate::buildfile::BuildFile;
use crate::settings::Settings;
use crate::source::{self, Kind, Place, Source};
use anyhow::{Context, Result, bail};
use std::path::{Path, PathBuf};
use std::process::Command;

const STEP: &str = concat!(include_str!("choices.sh"), include_str!("step.sh"));

pub struct Build<'a> {
    pub file: &'a Path,
    pub b: &'a BuildFile,
    pub arch: &'a str,
    pub settings: &'a Settings,
    /// Holds src/ (the sources, where the functions run), pkg/<name>/ (what
    /// each package function installs) and home/.
    pub work: PathBuf,
    /// Run check() too.
    pub check: bool,
    /// A first build: BOOTSTRAP=1 for the functions.
    pub bootstrap: bool,
    /// The functions run in a sandbox of their own: the system read-only,
    /// only the work directory writable. Off when the caller already
    /// confines the whole build.
    pub sandbox: bool,
    /// The caller already made this process root over a range of user ids
    /// (a build server that confines the build itself): the package
    /// functions run as they are.
    pub is_root: bool,
}

impl Build<'_> {
    fn src(&self) -> PathBuf { self.work.join("src") }
    pub fn pkg(&self, name: &str) -> PathBuf { self.work.join("pkg").join(name) }
    /// What a package says about itself once its function has run.
    /// The build's date: SOURCE_DATE_EPOCH, or the time the build began (kept
    /// in the work directory, so both halves of a build agree).
    pub fn epoch(&self) -> u64 {
        if let Some(e) = std::env::var("SOURCE_DATE_EPOCH").ok().and_then(|e| e.parse().ok()) {
            return e;
        }
        let kept = self.work.join("epoch");
        if let Some(e) = std::fs::read_to_string(&kept).ok().and_then(|e| e.trim().parse().ok()) {
            return e;
        }
        let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs());
        let _ = std::fs::write(&kept, now.to_string());
        now
    }

    pub fn meta(&self, name: &str) -> PathBuf { self.work.join("meta").join(name) }

    fn options(&self) -> Vec<&str> {
        self.b.fields.iter().filter(|(k, _)| k == "options").map(|(_, v)| v.as_str()).collect()
    }

    /// Start clean, and put every source where the functions expect it:
    /// files linked into src/, archives unpacked there, git sources checked
    /// out at what the build file names.
    pub fn lay_out(&self, place: &Place) -> Result<()> {
        // What an earlier build packed belongs to ids of the private range: only root over it removes that.
        let old = self.work.join("pkg");
        if old.symlink_metadata().is_ok() && std::fs::remove_dir_all(&old).is_err() {
            self.as_root(&["rm", "-rf", "--"], &[old])?;
        }
        let _ = std::fs::remove_dir_all(self.src());
        let _ = std::fs::remove_dir_all(self.work.join("meta"));
        let _ = std::fs::remove_file(self.work.join("epoch"));
        let _ = std::fs::remove_file(self.work.join("bootstrap"));
        for d in [self.src(), self.work.join("pkg"), self.work.join("home"), self.work.join("meta")] {
            std::fs::create_dir_all(&d).with_context(|| format!("creating {}", d.display()))?;
        }
        // For the other half of the build (--only package).
        if self.bootstrap {
            std::fs::write(self.work.join("bootstrap"), "")?;
        }
        let keep: Vec<&str> = self.b.fields.iter().filter(|(k, _)| k == "noextract").map(|(_, v)| v.as_str()).collect();
        for (s, _) in source::sources(self.b, self.arch)? {
            let from = place.path(&s);
            match s.kind {
                Kind::Git => self.check_out(&s, &from)?,
                _ => {
                    let link = self.src().join(&s.name);
                    std::os::unix::fs::symlink(&from, &link).with_context(|| format!("linking {}", s.name))?;
                    if !keep.contains(&s.name.as_str()) {
                        self.unpack(&s.name, &from)?;
                    }
                }
            }
        }
        Ok(())
    }

    fn unpack(&self, name: &str, file: &Path) -> Result<()> {
        let is_archive = Command::new("bsdtar").args(["-tf"]).arg(file).args(["-q", "*"]).stdout(std::process::Stdio::null()).stderr(std::process::Stdio::null()).status().is_ok_and(|s| s.success());
        if is_archive {
            println!("  unpacking {name}");
            // File names in archives are UTF-8 whatever the caller's locale is.
            if !Command::new("bsdtar").arg("-xf").arg(file).current_dir(self.src()).env("LC_CTYPE", "C.UTF-8").status()?.success() {
                bail!("{name} couldn't be unpacked");
            }
            return Ok(());
        }
        // A single compressed file, such as a patch: the file itself, uncompressed.
        let tool = match name.rsplit('.').next() {
            Some("gz" | "z" | "Z") => "gzip",
            Some("bz2" | "bz") => "bzip2",
            Some("xz") => "xz",
            Some("zst") => "zstd",
            _ => return Ok(()),
        };
        let to = self.src().join(name.rsplit_once('.').unwrap().0);
        let out = std::fs::File::create(&to)?;
        if !Command::new(tool).arg("-dcf").arg(file).stdout(out).status()?.success() {
            bail!("{name} couldn't be uncompressed");
        }
        Ok(())
    }

    fn check_out(&self, s: &Source, mirror: &Path) -> Result<()> {
        let dir = self.src().join(&s.name);
        println!("  checking out {}", s.name);
        let git = |args: &[&str], at: &Path| -> Result<bool> { Ok(Command::new("git").args(args).current_dir(at).status().context("running git")?.success()) };
        if !Command::new("git").args(["clone", "--quiet", "--origin=origin", "-s"]).arg(mirror).arg(&dir).status()?.success() {
            bail!("{} couldn't be checked out", s.name);
        }
        let Some((kind, value)) = &s.fragment else { return Ok(()) };
        let at = if kind == "branch" { format!("origin/{value}") } else { value.clone() };
        if kind == "tag" {
            // An annotated tag says its own name; one that says another was moved.
            let said = Command::new("git").args(["tag", "-l", "--format=%(tag)", value]).current_dir(&dir).output()?;
            let said = String::from_utf8_lossy(&said.stdout).trim().to_string();
            if !said.is_empty() && said != *value {
                bail!("{}: the tag {value} is really {said}", s.name);
            }
        }
        if !git(&["checkout", "--quiet", "--force", "--no-track", "-B", "package-build", &at, "--"], &dir)? {
            bail!("{}: {at} couldn't be checked out", s.name);
        }
        Ok(())
    }

    /// prepare(), build() and check() as yourself; then each package
    /// function as root over a private range of user ids, so the files it
    /// installs can belong to any user or group.
    /// prepare(), build() and check().
    pub fn build(&self) -> Result<()> {
        for step in ["prepare", "build", "check"] {
            if step == "check" && !self.check {
                continue;
            }
            if self.b.functions.iter().any(|f| f == step) {
                println!("==> {step}()");
                if !self.step(step, None, false)?.status()?.success() {
                    bail!("{step}() failed");
                }
            }
        }
        Ok(())
    }

    /// Each package function.
    /// What pkgver() prints on the laid-out sources.
    pub fn pkgver(&self) -> Result<String> {
        let out = self.step("pkgver", None, false)?.stderr(std::process::Stdio::inherit()).output()?;
        let text = String::from_utf8_lossy(&out.stdout);
        let version = text.lines().rev().find(|l| !l.trim().is_empty()).unwrap_or("").trim().to_string();
        if !out.status.success() || version.is_empty() {
            bail!("pkgver() failed");
        }
        if version.contains(|c: char| c.is_whitespace() || c == '-' || c == ':' || c == '/') {
            bail!("pkgver() gave {version:?}: a version has no space, hyphen, colon or slash");
        }
        Ok(version)
    }

    pub fn package(&self) -> Result<()> {
        let _ = std::fs::remove_file(self.work.join("meta").join(".vars"));
        for (name, _) in &self.b.packages {
            let function = if self.b.functions.iter().any(|f| *f == format!("package_{name}")) { format!("package_{name}") } else { "package".to_string() };
            if !self.b.functions.iter().any(|f| *f == function) {
                bail!("the build file has no {function}()");
            }
            println!("==> {function}()");
            self.as_root(&["mkdir", "-p", "--"], &[self.pkg(name)])?;
            if !self.step(&function, Some(name), true)?.status()?.success() {
                bail!("{function}() failed");
            }
        }
        Ok(())
    }

    /// A command to run as root over a private id range (`unshare` with
    /// the ranges /etc/subuid and /etc/subgid give you).
    pub fn root(&self) -> Command {
        if self.is_root {
            return Command::new("env");
        }
        let mut c = Command::new("unshare");
        c.args(["--user", "--map-root-user", "--map-auto", "--"]);
        c
    }

    fn as_root(&self, cmd: &[&str], paths: &[PathBuf]) -> Result<()> {
        if !self.root().args(cmd).args(paths).status().context("running unshare")?.success() {
            bail!("no private range of user ids: /etc/subuid and /etc/subgid need a line for you (name:100000:65536)");
        }
        Ok(())
    }

    fn step(&self, function: &str, package: Option<&str>, root: bool) -> Result<Command> {
        let dir = self.file.parent().context("a build file is in a directory")?;
        let mut c = if root { self.root() } else { Command::new("env") };
        if self.sandbox {
            c.args(["bwrap", "--ro-bind", "/", "/", "--dev", "/dev", "--proc", "/proc", "--tmpfs", "/tmp", "--tmpfs", "/var/tmp", "--bind"]).arg(&self.work).arg(&self.work).args(["--die-with-parent", "--chdir"]).arg(dir);
        } else if !root {
            c = Command::new("bash");
        }
        if self.sandbox || root {
            c.arg("bash");
        }
        c.args(["-c", STEP, "step"]).arg(self.file).arg(function);
        c.env_clear().env("PATH", std::env::var("PATH").unwrap_or_else(|_| "/usr/bin".into())).env("LANG", "C.UTF-8").env("HOME", self.work.join("home"));
        c.env("BOOTSTRAP", if self.bootstrap { "1" } else { "0" });
        c.env("SOURCE_DATE_EPOCH", self.epoch().to_string());
        for k in ["GNUPGHOME", "TERM", "CCACHE_DIR", "SCCACHE_DIR", "RUSTC_WRAPPER", "BUILD_FOR", "CHOICES"] {
            if let Ok(v) = std::env::var(k) {
                c.env(k, v);
            }
        }
        for (k, v) in self.settings.env(&self.options(), self.arch) {
            c.env(k, v);
        }
        c.env("startdir", dir).env("srcdir", self.src()).env("pkgdir", self.pkg(package.unwrap_or(&self.b.base)));
        if let Some(p) = package {
            c.env("NATIVE_PACKAGE", p).env("NATIVE_META", self.meta(p));
        }
        Ok(c)
    }

    /// Every file of a built package, as the package function left it:
    /// path, mode, owner and group ids.
    pub fn listing(&self, name: &str) -> Result<String> {
        let out = self.root().args(["find", "."]).args(["-printf", "%P\\t%M\\t%U:%G\\t%l\\n"]).current_dir(self.pkg(name)).output()?;
        let mut lines: Vec<&str> = std::str::from_utf8(&out.stdout)?.lines().filter(|l| !l.starts_with('\t')).collect();
        lines.sort();
        Ok(lines.join("\n"))
    }
}
