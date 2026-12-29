//! The official tree's list of build files (its index.toml): what a build
//! server can build for this machine, published or not. `native search`
//! shows the ones no repo has, and `native install` asks the build server for
//! one. It's only a list: buildbot fetches, and checks, the build file itself.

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
}

#[derive(Default, Deserialize)]
#[serde(default)]
struct Index {
    package: Vec<TreePkg>,
}

pub fn path(cfg: &Config, root: &Path) -> PathBuf {
    in_root(root, &cfg.repo_dir).join("tree.index.toml")
}

/// Download a newer list if there is one. Off (`tree_index = ""`): nothing.
pub fn refresh(cfg: &Config, root: &Path) -> Result<bool> {
    if cfg.tree_index.is_empty() {
        return Ok(false);
    }
    let p = path(cfg, root);
    if let Some(d) = p.parent() {
        std::fs::create_dir_all(d)?;
    }
    fetch::download_if_newer(&cfg.tree_index, &p)
}

/// The list as last downloaded: empty when off, never fetched or unreadable.
pub fn read(cfg: &Config, root: &Path) -> Vec<TreePkg> {
    if cfg.tree_index.is_empty() {
        return vec![];
    }
    std::fs::read_to_string(path(cfg, root)).ok().and_then(|s| toml::from_str::<Index>(&s).ok()).unwrap_or_default().package
}

/// The build file a package name stands for: its own folder, or one that makes it.
pub fn find<'a>(list: &'a [TreePkg], name: &str) -> Option<&'a TreePkg> {
    list.iter().find(|p| p.name == name).or_else(|| list.iter().find(|p| p.makes.iter().any(|m| m == name)))
}

impl TreePkg {
    /// What to say beside it: not built here, and what keeps it from working as it is.
    pub fn remark(&self) -> String {
        let mut r = vec!["not built yet".to_string()];
        if !self.needs.is_empty() {
            r.push(format!("needs {}", self.needs));
        }
        if self.system {
            r.push("touches the system".into());
        }
        r.join(" · ")
    }
}
