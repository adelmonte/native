//! The AUR's package list, for browsing. Nothing installs from the AUR
//! directly: forge adds a package to its tree, builds it, and it's
//! installed from forge like everything else.

use crate::config::Config;
use anyhow::{Context, Result};
use serde::Deserialize;
use std::io::{BufRead, Write};
use std::path::{Path, PathBuf};

const URL: &str = "https://aur.archlinux.org/packages-meta-v1.json.gz";

#[derive(Debug, Clone, Default)]
pub struct AurPkg {
    pub name: String,
    pub base: String,
    pub version: String,
    pub description: String,
    pub url: String,
    pub votes: u64,
    pub popularity: f64,
    /// When it was flagged out of date.
    pub out_of_date: Option<i64>,
    /// None: orphaned, nobody maintains it.
    pub maintainer: Option<String>,
    pub last_modified: i64,
}

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct Meta {
    name: String,
    package_base: String,
    version: String,
    description: Option<String>,
    #[serde(rename = "URL")]
    url: Option<String>,
    num_votes: u64,
    popularity: f64,
    out_of_date: Option<i64>,
    maintainer: Option<String>,
    last_modified: i64,
}

fn list_file(cfg: &Config, root: &Path) -> PathBuf {
    crate::fetch::preview_dir(cfg, root).join("aur.tsv")
}

/// Download the AUR's list if it changed and keep it as one line per
/// package (quick to read back). The number of packages.
pub fn refresh(cfg: &Config, root: &Path) -> Result<usize> {
    let dir = crate::fetch::preview_dir(cfg, root);
    std::fs::create_dir_all(&dir)?;
    let gz = dir.join("aur.json.gz");
    let list = list_file(cfg, root);
    if !crate::fetch::download_if_newer(URL, &gz)? && list.exists() {
        return Ok(load(cfg, root).len());
    }
    let text = std::io::read_to_string(flate2::read::GzDecoder::new(std::fs::File::open(&gz)?)).context("reading the AUR's list")?;
    let all: Vec<Meta> = serde_json::from_str(&text).context("reading the AUR's list")?;
    let tmp = dir.join("aur.tsv.part");
    let mut out = std::io::BufWriter::new(std::fs::File::create(&tmp)?);
    let clean = |s: &str| s.replace(['\t', '\n', '\r'], " ");
    for m in &all {
        writeln!(
            out,
            "{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}",
            m.name,
            m.package_base,
            m.version,
            m.num_votes,
            m.popularity,
            m.out_of_date.map(|t| t.to_string()).unwrap_or_default(),
            m.maintainer.as_deref().map(clean).unwrap_or_default(),
            m.last_modified,
            m.url.as_deref().map(clean).unwrap_or_default(),
            m.description.as_deref().map(clean).unwrap_or_default(),
        )?;
    }
    out.into_inner()?.sync_all()?;
    std::fs::rename(&tmp, &list)?;
    Ok(all.len())
}

/// The AUR's packages as of the last refresh; empty if there's never been one.
pub fn load(cfg: &Config, root: &Path) -> Vec<AurPkg> {
    let Ok(f) = std::fs::File::open(list_file(cfg, root)) else { return vec![] };
    std::io::BufReader::new(f)
        .lines()
        .map_while(Result::ok)
        .filter_map(|l| {
            let mut c = l.splitn(10, '\t');
            let mut next = || c.next().unwrap_or("").to_string();
            let (name, base, version, votes, popularity, ood, maintainer, modified, url, description) = (next(), next(), next(), next(), next(), next(), next(), next(), next(), next());
            (!name.is_empty()).then(|| AurPkg {
                name,
                base,
                version,
                description,
                url,
                votes: votes.parse().unwrap_or(0),
                popularity: popularity.parse().unwrap_or(0.0),
                out_of_date: ood.parse().ok(),
                maintainer: (!maintainer.is_empty()).then_some(maintainer),
                last_modified: modified.parse().unwrap_or(0),
            })
        })
        .collect()
}
