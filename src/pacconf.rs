//! Turning /etc/pacman.conf into /etc/native.toml, for the switch-over.

use anyhow::Result;
use std::collections::BTreeMap;

#[derive(Debug, Default, PartialEq)]
pub struct PacmanConf {
    pub hold_pkg: Vec<String>,
    pub ignore_pkg: Vec<String>,
    pub no_extract: Vec<String>,
    pub no_upgrade: Vec<String>,
    pub parallel_downloads: Option<i64>,
    /// Repos with a direct Server line, in order.
    pub servers: Vec<(String, String)>,
    /// Repos that come from a mirrorlist (Include), with its path.
    pub mirrored: Vec<(String, String)>,
}

pub fn parse(text: &str) -> PacmanConf {
    let mut c = PacmanConf::default();
    let mut section = String::new();
    let mut seen: BTreeMap<String, bool> = BTreeMap::new();
    for line in text.lines() {
        let line = line.split('#').next().unwrap_or("").trim();
        if line.is_empty() {
            continue;
        }
        if let Some(name) = line.strip_prefix('[').and_then(|l| l.strip_suffix(']')) {
            section = name.to_string();
            continue;
        }
        let (key, value) = match line.split_once('=') {
            Some((k, v)) => (k.trim(), v.trim()),
            None => (line, ""),
        };
        let words = || value.split_whitespace().map(String::from).collect::<Vec<_>>();
        // pacman matches these paths without a leading slash; one with a slash never matches.
        let paths = || words().into_iter().map(|w| w.trim_start_matches('/').to_string()).collect::<Vec<_>>();
        if section == "options" {
            match key {
                "HoldPkg" => c.hold_pkg.extend(words()),
                "IgnorePkg" => c.ignore_pkg.extend(words()),
                "NoExtract" => c.no_extract.extend(paths()),
                "NoUpgrade" => c.no_upgrade.extend(paths()),
                "ParallelDownloads" => c.parallel_downloads = value.parse().ok(),
                _ => {}
            }
        } else if !section.is_empty() {
            match key {
                "Server" if !seen.contains_key(&section) => {
                    seen.insert(section.clone(), true);
                    c.servers.push((section.clone(), value.to_string()));
                }
                "Include" if !seen.contains_key(&section) => {
                    seen.insert(section.clone(), false);
                    c.mirrored.push((section.clone(), value.to_string()));
                }
                _ => {}
            }
        }
    }
    c
}

/// native.toml for this pacman.conf.
pub fn to_native(c: &PacmanConf) -> Result<String> {
    let mut protect: Vec<String> = crate::config::Config::default().protect;
    for p in &c.hold_pkg {
        if p != "pacman" && !protect.contains(p) {
            protect.push(p.clone());
        }
    }
    let mut t = toml::Table::new();
    let arr = |v: &[String]| toml::Value::Array(v.iter().map(|s| toml::Value::String(s.clone())).collect());
    t.insert("protect".into(), arr(&protect));
    t.insert("hold".into(), arr(&c.ignore_pkg));
    t.insert("skip".into(), arr(&c.no_extract));
    t.insert("keep".into(), arr(&c.no_upgrade));
    if let Some(n) = c.parallel_downloads {
        t.insert("downloads".into(), toml::Value::Integer(n.clamp(1, 64)));
    }
    let repos: Vec<toml::Value> = c
        .servers
        .iter()
        .map(|(name, server)| {
            let mut r = toml::Table::new();
            r.insert("name".into(), toml::Value::String(name.clone()));
            r.insert("server".into(), toml::Value::String(server.clone()));
            toml::Value::Table(r)
        })
        .collect();
    t.insert("repos".into(), toml::Value::Array(repos));
    let upstream: Vec<toml::Value> = c
        .mirrored
        .iter()
        .map(|(name, list)| {
            let mut r = toml::Table::new();
            r.insert("name".into(), toml::Value::String(name.clone()));
            r.insert("mirrorlist".into(), toml::Value::String(list.clone()));
            toml::Value::Table(r)
        })
        .collect();
    if !upstream.is_empty() {
        t.insert("upstream".into(), toml::Value::Array(upstream));
    }
    let mut out = String::from("# /etc/native.toml, converted from /etc/pacman.conf.\n");
    if !c.mirrored.is_empty() {
        out += "# [[upstream]] repos supply what forge doesn't have yet; forge adopts it from there.\n";
    }
    out += "\n";
    out += &toml::to_string(&t)?;
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn converts() {
        let c = parse(
            "[options]\nHoldPkg = pacman glibc\nNoExtract = usr/share/fonts/noto/* !*NotoMono-*\nNoExtract = /usr/lib/firefox/pingsender\nNoUpgrade = etc/x\nColor\n\n[forge]\nServer = http://forge:8081/forge\n\n[extra]\nSigLevel = PackageRequired\nInclude = /etc/pacman.d/mirrorlist\n",
        );
        assert_eq!(c.no_extract, ["usr/share/fonts/noto/*", "!*NotoMono-*", "usr/lib/firefox/pingsender"]);
        assert_eq!(c.servers, [("forge".to_string(), "http://forge:8081/forge".to_string())]);
        assert_eq!(c.mirrored, [("extra".to_string(), "/etc/pacman.d/mirrorlist".to_string())]);
        let text = to_native(&c).unwrap();
        let cfg: crate::config::Config = toml::from_str(&text).unwrap();
        assert_eq!(cfg.repos[0].name, "forge");
        assert_eq!(cfg.upstream[0].name, "extra");
        assert_eq!(cfg.upstream[0].mirrorlist, std::path::Path::new("/etc/pacman.d/mirrorlist"));
        assert!(cfg.protect.contains(&"glibc".to_string()) && !cfg.protect.contains(&"pacman".to_string()));
        assert_eq!(cfg.keep, ["etc/x"]);
    }
}
