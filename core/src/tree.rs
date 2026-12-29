//! Lists of build files (a tree's index.toml): the official tree's, and
//! others such as the hub's submissions. What a build server can build for
//! this machine, published or not: `native search` shows the ones no repo
//! has, and `native install` asks the build server for one. They're only
//! lists: buildbot fetches, and checks, the build file itself.

use crate::config::{Config, in_root};
use crate::fetch;
use anyhow::Result;
use serde::Deserialize;
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(default)]
pub struct TreePkg {
    pub name: String,
    pub version: String,
    pub description: String,
    /// `built`: it was built once as it is.
    pub status: String,
    pub x11: bool,
    /// It touches the system: look at it before using it.
    pub system: bool,
    /// What it works only with (`systemd`, `systemd or elogind`).
    pub needs: String,
    pub note: String,
    /// Its packages, where they have other names than its folder.
    pub makes: Vec<String>,
    /// Where buildbot adds it from, for one outside the server's tree (a
    /// submission's git address). Empty: from the tree the server follows.
    pub source: String,
}

#[derive(Default, Deserialize)]
#[serde(default)]
struct Index {
    package: Vec<TreePkg>,
}

/// Where the list at position `i` of `tree_index` is kept.
pub fn path(cfg: &Config, root: &Path, i: usize) -> PathBuf {
    in_root(root, &cfg.repo_dir).join(if i == 0 { "tree.index.toml".into() } else { format!("tree.index-{i}.toml") })
}

/// Download each list that's newer. None named: nothing. One that can't be
/// fetched doesn't stop the rest.
pub fn refresh(cfg: &Config, root: &Path) -> Result<bool> {
    let mut changed = false;
    let mut failed = None;
    for (i, url) in cfg.tree_index.iter().enumerate() {
        let p = path(cfg, root, i);
        if let Some(d) = p.parent() {
            std::fs::create_dir_all(d)?;
        }
        match fetch::download_if_newer(url, &p) {
            Ok(c) => changed |= c,
            Err(e) => failed = Some(e.context(url.clone())),
        }
    }
    failed.map_or(Ok(changed), Err)
}

/// The lists as last downloaded, in order, a name only once: empty when none
/// is named, fetched or readable.
pub fn read(cfg: &Config, root: &Path) -> Vec<TreePkg> {
    let mut all: Vec<TreePkg> = vec![];
    for i in 0..cfg.tree_index.len() {
        let list = std::fs::read_to_string(path(cfg, root, i)).ok().and_then(|s| toml::from_str::<Index>(&s).ok()).unwrap_or_default().package;
        for p in list {
            if !all.iter().any(|a| a.name == p.name) {
                all.push(p);
            }
        }
    }
    all
}

/// The build file a package name stands for: its own folder, or one that makes it.
pub fn find<'a>(list: &'a [TreePkg], name: &str) -> Option<&'a TreePkg> {
    list.iter().find(|p| p.name == name).or_else(|| list.iter().find(|p| p.makes.iter().any(|m| m == name)))
}

impl TreePkg {
    /// What to say beside it: not built here, and what keeps it from working as it is.
    pub fn remark(&self) -> String {
        let mut r = vec!["not built yet".to_string()];
        if !self.source.is_empty() {
            r.push("a user submission".into());
        }
        if !self.needs.is_empty() {
            r.push(format!("needs {}", self.needs));
        }
        if self.system {
            r.push("touches the system".into());
        }
        r.join(" · ")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_first_list_wins() {
        let dir = std::env::temp_dir().join(format!("native-tree-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let cfg = Config { repo_dir: dir.clone(), tree_index: vec!["https://a".into(), "https://b".into()], ..Config::default() };
        std::fs::write(path(&cfg, Path::new("/"), 0), "[[package]]\nname = \"hexyl\"\nversion = \"1\"\n").unwrap();
        std::fs::write(path(&cfg, Path::new("/"), 1), "[[package]]\nname = \"hexyl\"\nversion = \"2\"\nsource = \"https://git/submissions/hexyl\"\n[[package]]\nname = \"tool\"\nsource = \"https://git/submissions/tool\"\n").unwrap();
        let all = read(&cfg, Path::new("/"));
        std::fs::remove_dir_all(&dir).unwrap();
        assert_eq!(all.len(), 2);
        assert_eq!((all[0].version.as_str(), all[0].source.as_str()), ("1", ""));
        assert!(all[1].remark().contains("a user submission"));
    }
}
