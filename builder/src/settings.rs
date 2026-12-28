//! How packages are built here: compiler flags and what a package gets by
//! default. The `[build]` section of the config file; a build file's
//! `options` turn single things on or off for itself.

use anyhow::{Context, Result, bail};
use std::path::Path;

#[derive(Debug, Clone)]
pub struct Settings {
    pub cflags: String,
    pub cxxflags: String,
    pub ldflags: String,
    pub ltoflags: String,
    pub debug_cflags: String,
    pub rustflags: String,
    pub debug_rustflags: String,
    pub makeflags: String,
    pub packager: String,
    /// strip's arguments for programs, shared libraries and static ones.
    pub strip_binaries: String,
    pub strip_shared: String,
    pub strip_static: String,
    /// Where man and info pages are (compressed with `zipman`), where
    /// documentation is (removed with `!docs`), and what `purge` removes:
    /// a path, or a file name with `*`.
    pub man_dirs: Vec<String>,
    pub doc_dirs: Vec<String>,
    pub purge: Vec<String>,
    /// How hard zstd packs a package, 1 to 22: higher is smaller and slower
    /// to make, and as fast to unpack. And on how many threads (0: all).
    pub compress_level: u32,
    pub compress_threads: u32,
    /// A package built with the debug option also gives <name>-debug: the
    /// symbols strip takes out, under usr/lib/debug.
    pub debug_packages: bool,
    /// Warn about what looks wrong in a package: files in odd places or
    /// naming the build directory, a missing license.
    pub checks: bool,
    /// More variables for the build steps (`[build.env]`).
    pub env: Vec<(String, String)>,
    /// What holds unless a build file's `options` says otherwise.
    pub options: Vec<String>,
    /// What packages are built with or without, where a build file has that choice: names, -name for without.
    pub choices: Vec<String>,
    /// The inits a package's service files are made ready for besides
    /// init-sv, none unless named (a machine's build server names its init); `!services` in a build file leaves them out for it.
    pub service_inits: Vec<String>,
    /// Whether a package's policies for dbus-daemon are made ready for
    /// bus-daemon too; `!busnames` in a build file leaves that out for it.
    pub bus_names: bool,
}

impl Default for Settings {
    fn default() -> Self {
        let jobs = std::thread::available_parallelism().map(|n| n.get()).unwrap_or(1);
        let cflags = "-march=x86-64 -mtune=generic -O2 -pipe -fno-plt -fexceptions -Wp,-D_FORTIFY_SOURCE=3 -Wformat -Werror=format-security -fstack-clash-protection -fcf-protection -fno-omit-frame-pointer -mno-omit-leaf-frame-pointer";
        Settings {
            cflags: cflags.into(),
            cxxflags: format!("{cflags} -Wp,-D_GLIBCXX_ASSERTIONS"),
            ldflags: "-Wl,-O1 -Wl,--sort-common -Wl,--as-needed -Wl,-z,relro -Wl,-z,now -Wl,-z,pack-relative-relocs".into(),
            ltoflags: "-flto=auto".into(),
            debug_cflags: "-g".into(),
            rustflags: "-Cforce-frame-pointers=yes".into(),
            debug_rustflags: "-C debuginfo=2".into(),
            makeflags: format!("-j{jobs}"),
            packager: "Unknown Packager".into(),
            strip_binaries: "--strip-all".into(),
            strip_shared: "--strip-unneeded".into(),
            strip_static: "--strip-debug".into(),
            man_dirs: ["usr/man", "usr/info", "usr/share/man", "usr/share/info", "usr/local/man", "usr/local/info", "usr/local/share/man", "usr/local/share/info"].map(String::from).to_vec(),
            doc_dirs: ["usr/doc", "usr/share/doc", "usr/share/gtk-doc", "usr/local/doc", "usr/local/share/doc", "usr/local/share/gtk-doc"].map(String::from).to_vec(),
            purge: ["usr/info/dir", "usr/share/info/dir", ".packlist", "*.pod"].map(String::from).to_vec(),
            compress_level: 19,
            compress_threads: 0,
            debug_packages: false,
            checks: true,
            env: vec![],
            options: ["strip", "docs", "!libtool", "!staticlibs", "emptydirs", "zipman", "purge", "!debug", "lto"].map(String::from).to_vec(),
            choices: vec![],
            service_inits: vec![],
            bus_names: true,
        }
    }
}

impl Settings {
    /// The `[build]` section of `file`; the defaults when there is none.
    pub fn load(file: &Path) -> Result<Settings> {
        let mut s = Settings::default();
        let Ok(text) = std::fs::read_to_string(file) else { return Ok(s) };
        let all: toml::Table = text.parse().with_context(|| format!("reading {}", file.display()))?;
        let Some(build) = all.get("build").and_then(|b| b.as_table()) else { return Ok(s) };
        for (slot, key) in [
            (&mut s.cflags, "cflags"),
            (&mut s.cxxflags, "cxxflags"),
            (&mut s.ldflags, "ldflags"),
            (&mut s.ltoflags, "ltoflags"),
            (&mut s.debug_cflags, "debug_cflags"),
            (&mut s.rustflags, "rustflags"),
            (&mut s.debug_rustflags, "debug_rustflags"),
            (&mut s.makeflags, "makeflags"),
            (&mut s.packager, "packager"),
            (&mut s.strip_binaries, "strip_binaries"),
            (&mut s.strip_shared, "strip_shared"),
            (&mut s.strip_static, "strip_static"),
        ] {
            if let Some(v) = build.get(key).and_then(|v| v.as_str()) {
                *slot = v.to_string();
            }
        }
        for (slot, key) in [(&mut s.options, "options"), (&mut s.man_dirs, "man_dirs"), (&mut s.doc_dirs, "doc_dirs"), (&mut s.purge, "purge"), (&mut s.choices, "choices"), (&mut s.service_inits, "service_inits")] {
            if let Some(list) = build.get(key).and_then(|v| v.as_array()) {
                *slot = list.iter().filter_map(|v| v.as_str().map(String::from)).collect();
            }
        }
        for (slot, key) in [(&mut s.compress_level, "compress_level"), (&mut s.compress_threads, "compress_threads")] {
            if let Some(n) = build.get(key).and_then(|v| v.as_integer()) {
                *slot = n.clamp(0, 22) as u32;
            }
        }
        s.compress_level = s.compress_level.max(1);
        for (slot, key) in [(&mut s.debug_packages, "debug_packages"), (&mut s.checks, "checks"), (&mut s.bus_names, "bus_names")] {
            if let Some(v) = build.get(key).and_then(|v| v.as_bool()) {
                *slot = v;
            }
        }
        if let Some(other) = s.service_inits.iter().find(|i| !crate::services::KNOWN.contains(&i.as_str())) {
            bail!("{}: service_inits has {other}; there is {}", file.display(), crate::services::KNOWN.join(", "));
        }
        if let Some(env) = build.get("env").and_then(|v| v.as_table()) {
            s.env = env.iter().filter_map(|(k, v)| Some((k.clone(), v.as_str()?.to_string()))).collect();
        }
        Ok(s)
    }

    /// Whether `name` is on: the build file's word (`name` or `!name`) over the default.
    pub fn on(&self, own: &[&str], name: &str) -> bool {
        let said = |list: &mut dyn Iterator<Item = &str>| list.filter_map(|o| if o == name { Some(true) } else if o.strip_prefix('!') == Some(name) { Some(false) } else { None }).last();
        said(&mut own.iter().copied()).or_else(|| said(&mut self.options.iter().map(String::as_str))).unwrap_or(false)
    }

    /// Whether to make a package's names for bus-daemon; not with `!busnames`.
    pub fn bus_names(&self, own: &[&str]) -> bool {
        self.bus_names && !own.contains(&"!busnames")
    }

    /// The inits to make a package's services for; none with `!services`.
    pub fn inits(&self, own: &[&str]) -> &[String] {
        let off = own.iter().copied().chain(self.options.iter().map(String::as_str).filter(|_| !own.contains(&"services"))).any(|o| o == "!services");
        if off { &[] } else { &self.service_inits }
    }

    /// The environment the build steps run with.
    pub fn env(&self, own: &[&str], arch: &str) -> Vec<(String, String)> {
        let mut out: Vec<(&str, String)> = vec![("CARCH", arch.to_string()), ("CHOST", format!("{arch}-pc-linux-gnu")), ("PACKAGER", self.packager.clone())];
        // buildflags and makeflags are on unless the build file turns them off.
        let off = |name: &str| own.iter().any(|o| o.strip_prefix('!') == Some(name));
        if !off("buildflags") {
            let (mut c, mut cxx, mut ld, mut rust) = (self.cflags.clone(), self.cxxflags.clone(), self.ldflags.clone(), self.rustflags.clone());
            if self.on(own, "debug") {
                c = format!("{c} {}", self.debug_cflags);
                cxx = format!("{cxx} {}", self.debug_cflags);
                rust = format!("{rust} {}", self.debug_rustflags);
            }
            if self.on(own, "lto") {
                c = format!("{c} {}", self.ltoflags);
                cxx = format!("{cxx} {}", self.ltoflags);
                ld = format!("{ld} {}", self.ltoflags);
            }
            out.extend([("CFLAGS", c), ("CXXFLAGS", cxx), ("LDFLAGS", ld), ("RUSTFLAGS", rust)]);
        }
        if !off("makeflags") {
            out.push(("MAKEFLAGS", self.makeflags.clone()));
        }
        let mut out: Vec<(String, String)> = out.into_iter().map(|(k, v)| (k.to_string(), v)).collect();
        out.extend(self.env.iter().cloned());
        // ccache's compiler links come first in PATH.
        if self.on(own, "ccache") {
            let path = self.env.iter().find(|(k, _)| k == "PATH").map(|(_, v)| v.clone()).or_else(|| std::env::var("PATH").ok()).unwrap_or_else(|| "/usr/bin".into());
            out.push(("PATH".into(), format!("/usr/lib/ccache/bin:{path}")));
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_build_files_options_win() {
        let s = Settings::default();
        assert!(s.on(&[], "lto") && !s.on(&["!lto"], "lto"));
        assert!(!s.on(&[], "staticlibs") && s.on(&["staticlibs"], "staticlibs"));
        let env = |own: &[&str]| s.env(own, "x86_64");
        assert!(env(&[]).iter().any(|(k, v)| k == "CFLAGS" && v.ends_with("-flto=auto")));
        assert!(env(&["!lto"]).iter().any(|(k, v)| k == "LDFLAGS" && !v.contains("lto")));
        assert!(!env(&["!buildflags"]).iter().any(|(k, _)| k == "CFLAGS"));
        assert!(env(&["ccache"]).iter().any(|(k, v)| k == "PATH" && v.starts_with("/usr/lib/ccache/bin:")) && !env(&[]).iter().any(|(k, _)| k == "PATH"));
        assert!(s.inits(&[]).is_empty());
        let named = Settings { service_inits: vec!["runit".into()], ..Settings::default() };
        assert!(named.inits(&[]) == ["runit"] && named.inits(&["!services"]).is_empty());
        assert!(env(&["debug"]).iter().any(|(k, v)| k == "CFLAGS" && v.contains(" -g")));
    }
}
