//! A build file's sources: fetching them into the source cache and checking
//! them against its checksums and signing keys.

use crate::buildfile::BuildFile;
use anyhow::{Context, Result, bail};
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

const SUMS: [&str; 7] = ["md5", "sha1", "sha224", "sha256", "sha384", "sha512", "b2"];

#[derive(Debug, PartialEq, Clone)]
pub enum Kind {
    /// A file beside the build file.
    Local,
    /// Downloaded with curl.
    Url,
    Git,
}

#[derive(Debug, PartialEq, Clone)]
pub struct Source {
    /// What it is called in the cache and the build directory.
    pub name: String,
    /// Where it comes from, without the name, `git+`, fragment and query.
    pub url: String,
    pub kind: Kind,
    /// `#tag=…`, `#commit=…` or `#branch=…` of a git source.
    pub fragment: Option<(String, String)>,
    /// `?signed`: the tag or commit must carry a listed key's signature.
    pub signed: bool,
}

impl Source {
    pub fn parse(entry: &str) -> Result<Source> {
        let (given, rest) = match entry.split_once("::") {
            Some((n, r)) => (Some(n), r),
            None => (None, entry),
        };
        let Some((proto, _)) = rest.split_once("://") else {
            return Ok(Source { name: given.unwrap_or(rest.rsplit('/').next().unwrap_or(rest)).to_string(), url: rest.to_string(), kind: Kind::Local, fragment: None, signed: false });
        };
        match proto.split('+').next().unwrap_or(proto) {
            "git" => {
                let url = rest.strip_prefix("git+").unwrap_or(rest);
                let (url, fragment) = match url.split_once('#') {
                    Some((u, f)) => (u, Some(f)),
                    None => (url, None),
                };
                // The query can come before the fragment or after it.
                let (fragment, q1) = match fragment.map(|f| f.split_once('?').unwrap_or((f, ""))) {
                    Some((f, q)) => (Some(f), q),
                    None => (None, ""),
                };
                let (url, q2) = url.split_once('?').unwrap_or((url, ""));
                let fragment = match fragment {
                    Some(f) => match f.split_once('=') {
                        Some((k @ ("tag" | "commit" | "branch"), v)) => Some((k.to_string(), v.to_string())),
                        _ => bail!("{entry}: a git source's reference is #tag=, #commit= or #branch="),
                    },
                    None => None,
                };
                let base = url.trim_end_matches('/').rsplit('/').next().unwrap_or(url);
                let name = given.unwrap_or(base.strip_suffix(".git").unwrap_or(base)).to_string();
                Ok(Source { name, url: url.to_string(), kind: Kind::Git, fragment, signed: q1 == "signed" || q2 == "signed" })
            }
            "http" | "https" | "ftp" => {
                Ok(Source { name: given.unwrap_or(rest.rsplit('/').next().unwrap_or(rest)).to_string(), url: rest.to_string(), kind: Kind::Url, fragment: None, signed: false })
            }
            other => bail!("{entry}: {other} sources aren't supported"),
        }
    }

    /// A detached signature, and the source it signs.
    fn signs(&self) -> Option<&str> {
        [".sig", ".sign", ".asc"].iter().find_map(|ext| self.name.strip_suffix(ext))
    }
}

/// Where sources are: files beside the build file, the rest in the cache.
pub struct Place<'a> {
    pub dir: &'a Path,
    pub cache: &'a Path,
}

impl Place<'_> {
    pub fn path(&self, s: &Source) -> PathBuf {
        let beside = self.dir.join(&s.name);
        if s.kind == Kind::Local || (s.kind == Kind::Url && beside.is_file()) { beside } else { self.cache.join(&s.name) }
    }
}

/// The build file's sources for `arch`, with each one's checksums by kind.
pub fn sources(b: &BuildFile, arch: &str) -> Result<Vec<(Source, Vec<(&'static str, String)>)>> {
    listed(b, arch, true)
}

/// `sources`; with `strict` off, checksums that don't match the sources in
/// number are left out (they are about to be written anew).
fn listed(b: &BuildFile, arch: &str, strict: bool) -> Result<Vec<(Source, Vec<(&'static str, String)>)>> {
    let mut out = vec![];
    for suffix in [String::new(), format!("_{arch}")] {
        let entries: Vec<&str> = b.fields.iter().filter(|(k, _)| *k == format!("source{suffix}")).map(|(_, v)| v.as_str()).collect();
        let mut sums: Vec<Vec<(&'static str, String)>> = vec![vec![]; entries.len()];
        for kind in SUMS {
            let values: Vec<&str> = b.fields.iter().filter(|(k, _)| *k == format!("{kind}sums{suffix}")).map(|(_, v)| v.as_str()).collect();
            if values.is_empty() {
                continue;
            }
            if values.len() != entries.len() && !strict {
                continue;
            }
            if values.len() != entries.len() {
                bail!("{kind}sums{suffix} has {} entries for {} sources", values.len(), entries.len());
            }
            for (i, v) in values.iter().enumerate() {
                sums[i].push((kind, v.to_string()));
            }
        }
        for (e, s) in entries.iter().zip(sums) {
            out.push((Source::parse(e)?, s));
        }
    }
    Ok(out)
}

/// curl's exit code when no TLS connection could be made.
const NO_TLS: i32 = 35;

/// The signature algorithms in common use. Some servers (sndio.org, mandoc.bsd.lv)
/// break off when offered all of OpenSSL's. The certificate is checked either way.
const SIGALGS: &str = "ecdsa_secp256r1_sha256:ecdsa_secp384r1_sha384:ed25519:rsa_pss_rsae_sha256:rsa_pss_rsae_sha384:rsa_pss_rsae_sha512:rsa_pkcs1_sha256:rsa_pkcs1_sha384:rsa_pkcs1_sha512";

/// Bring every source into the cache. `update` also refreshes git mirrors
/// that are already there.
pub fn fetch(b: &BuildFile, arch: &str, place: &Place, update: bool) -> Result<()> {
    std::fs::create_dir_all(place.cache)?;
    for (s, sums) in listed(b, arch, !update)? {
        let path = place.path(&s);
        match s.kind {
            Kind::Local => {
                if !path.is_file() {
                    bail!("{} isn't beside the build file", s.name);
                }
            }
            Kind::Url => {
                if path.is_file() {
                    // One beside the build file is the user's own.
                    if !path.starts_with(place.cache) || matches(&path, &sums)? {
                        continue;
                    }
                    // A server's bad moment would otherwise fail every build after it.
                    eprintln!("  {} in the source cache doesn't match its checksum: fetching it again", s.name);
                    std::fs::remove_file(&path)?;
                }
                eprintln!("  fetching {}", s.name);
                let part = place.cache.join(format!("{}.part", s.name));
                let curl = |more: &[&str]| {
                    Command::new("curl").args(["-qgb", "", "-fLC", "-", "--retry", "3", "--retry-delay", "3"]).args(more).arg("-o").arg(&part).arg(&s.url).status().context("running curl")
                };
                let mut ok = curl(&[])?;
                if ok.code() == Some(NO_TLS) {
                    eprintln!("  trying once more with a shorter list of signature algorithms");
                    ok = curl(&["--sigalgs", SIGALGS])?;
                }
                if !ok.success() {
                    bail!("{} couldn't be fetched from {}", s.name, s.url);
                }
                std::fs::rename(&part, &path)?;
            }
            Kind::Git => {
                if !path.join("HEAD").is_file() {
                    eprintln!("  cloning {}", s.name);
                    if !Command::new("git").args(["clone", "--quiet", "--origin=origin", "--mirror", &s.url]).arg(&path).status().context("running git")?.success() {
                        bail!("{} couldn't be cloned from {}", s.name, s.url);
                    }
                } else if update {
                    let had = git(&path).args(["config", "--get", "remote.origin.url"]).output()?;
                    let had = String::from_utf8_lossy(&had.stdout).trim().to_string();
                    if had.trim_end_matches(".git") != s.url.trim_end_matches(".git") {
                        bail!("{} in the source cache is a clone of {had}, not of {}", s.name, s.url);
                    }
                    eprintln!("  updating {}", s.name);
                    // Without the network the mirror as it is may still hold what's asked for.
                    if !git(&path).args(["fetch", "--quiet", "--all", "-p"]).status()?.success() {
                        eprintln!("  {} couldn't be updated; going on with what's there", s.name);
                    }
                }
                // Nothing in the repository may change what an archive of it holds.
                let info = path.join("info");
                std::fs::create_dir_all(&info)?;
                std::fs::write(info.join("attributes"), "* -export-subst -export-ignore\n")?;
            }
        }
    }
    Ok(())
}

/// Whether a downloaded file has the checksums the build file gives.
fn matches(path: &Path, sums: &[(&'static str, String)]) -> Result<bool> {
    for (kind, want) in sums.iter().filter(|(_, want)| want != "SKIP") {
        if hash(kind, std::fs::File::open(path)?)? != want.to_lowercase() {
            return Ok(false);
        }
    }
    Ok(true)
}

fn git(repo: &Path) -> Command {
    let mut c = Command::new("git");
    c.args(["-c", "safe.bareRepository=all", "-c", "core.abbrev=no", "-C"]).arg(repo);
    c
}

/// Check every source against its checksums, and every signature against
/// the build file's keys. All problems are reported, not only the first.
pub fn verify(b: &BuildFile, arch: &str, place: &Place) -> Result<()> {
    let all = sources(b, arch)?;
    let keys: Vec<String> = b.fields.iter().filter(|(k, _)| k == "validpgpkeys").map(|(_, v)| v.to_uppercase()).collect();
    let mut bad = vec![];
    // Keys kept beside the build file (keys/pgp/*.asc) are the ones to check with.
    if let Ok(dir) = std::fs::read_dir(place.dir.join("keys/pgp")) {
        for file in dir.filter_map(|e| e.ok()).map(|e| e.path()).filter(|p| p.extension().is_some_and(|x| x == "asc")) {
            let _ = Command::new("gpg").args(["--quiet", "--batch", "--import"]).arg(&file).stderr(Stdio::null()).status();
        }
    }
    if !all.is_empty() && all.iter().all(|(_, sums)| sums.is_empty()) {
        bail!("the build file has no checksums for its sources");
    }
    for (s, sums) in &all {
        let path = place.path(s);
        for (kind, want) in sums {
            if want == "SKIP" {
                continue;
            }
            let got = match s.kind {
                Kind::Git => match &s.fragment {
                    Some((k, v)) if k != "branch" => {
                        let mut child = git(&path).args(["archive", "--format", "tar", v]).stdout(Stdio::piped()).stderr(Stdio::null()).spawn().context("running git")?;
                        let sum = hash(kind, child.stdout.take().unwrap())?;
                        if !child.wait()?.success() {
                            bad.push(format!("{}: {v} isn't in the repository", s.name));
                            continue;
                        }
                        sum
                    }
                    _ => {
                        bad.push(format!("{}: a checksum needs #tag= or #commit=", s.name));
                        continue;
                    }
                },
                _ => match std::fs::File::open(&path) {
                    Ok(f) => hash(kind, f)?,
                    Err(_) => {
                        bad.push(format!("{}: not fetched", s.name));
                        continue;
                    }
                },
            };
            if got != want.to_lowercase() {
                bad.push(format!("{}: {kind} checksum is {got}, the build file says {want}", s.name));
            }
        }
        let status = if s.kind == Kind::Git && s.signed {
            let (what, at) = match &s.fragment {
                Some((k, v)) if k == "tag" => ("verify-tag", v.as_str()),
                Some((_, v)) => ("verify-commit", v.as_str()),
                None => ("verify-commit", "HEAD"),
            };
            let out = git(&path).args([what, "--raw", at]).output().context("running git")?;
            Some(String::from_utf8_lossy(&out.stderr).to_string())
        } else if let Some(signed) = s.signs() {
            let Some((data, _)) = all.iter().find(|(o, _)| o.name == signed) else { continue };
            let out = Command::new("gpg").args(["--quiet", "--batch", "--status-fd", "1", "--verify"]).arg(&path).arg(place.path(data)).stderr(Stdio::null()).output().context("running gpg")?;
            Some(String::from_utf8_lossy(&out.stdout).to_string())
        } else {
            None
        };
        if let Some(status) = status
            && let Err(why) = signature(&status, &keys)
        {
            bad.push(format!("{}: {why}", s.name));
        }
    }
    if !bad.is_empty() {
        bail!("{}", bad.join("\n"));
    }
    Ok(())
}

/// What gpg's status lines say about a signature, against the listed keys.
fn signature(status: &str, keys: &[String]) -> std::result::Result<(), String> {
    let mut good = None;
    let mut fingerprint = None;
    let mut trusted = false;
    for line in status.lines() {
        let words: Vec<&str> = line.split_whitespace().collect();
        if words.first() != Some(&"[GNUPG:]") || words.len() < 2 {
            continue;
        }
        match words[1] {
            "GOODSIG" | "EXPSIG" | "EXPKEYSIG" => good = good.or(Some(true)),
            "BADSIG" => return Err("the signature doesn't match".into()),
            "REVKEYSIG" => return Err("signed with a revoked key".into()),
            "ERRSIG" => return Err(if words.get(7) == Some(&"9") { format!("signed with a key that isn't in the keyring ({})", words.get(2).unwrap_or(&"?")) } else { "the signature can't be checked".into() }),
            // Signed with a subkey: the primary key's fingerprint is the last field.
            "VALIDSIG" => fingerprint = words.get(11).or(words.get(2)).map(|f| f.to_uppercase()),
            "TRUST_FULLY" | "TRUST_ULTIMATE" | "TRUST_MARGINAL" => trusted = true,
            _ => {}
        }
    }
    if good.is_none() {
        return Err("no signature found".into());
    }
    let Some(fpr) = fingerprint else { return Err("the signature isn't valid".into()) };
    if keys.is_empty() {
        return if trusted { Ok(()) } else { Err(format!("signed by {fpr}, which the build file doesn't list")) };
    }
    if keys.contains(&fpr) { Ok(()) } else { Err(format!("signed by {fpr}, which the build file doesn't list")) }
}

/// The checksum arrays the fetched sources give, as a build file writes
/// them: one array per kind the build file uses (sha256 if it has none).
/// Signature files and git sources without a tag or commit are SKIP.
pub fn new_sums(b: &BuildFile, arch: &str, place: &Place) -> Result<String> {
    let mut out = String::new();
    for suffix in [String::new(), format!("_{arch}")] {
        let entries: Vec<&str> = b.fields.iter().filter(|(k, _)| *k == format!("source{suffix}")).map(|(_, v)| v.as_str()).collect();
        if entries.is_empty() {
            continue;
        }
        let mut kinds: Vec<&str> = SUMS.into_iter().filter(|kind| b.fields.iter().any(|(k, _)| *k == format!("{kind}sums{suffix}"))).collect();
        if kinds.is_empty() {
            kinds.push("sha256");
        }
        for kind in kinds {
            let head = format!("{kind}sums{suffix}=(");
            let mut lines = vec![];
            for e in &entries {
                let s = Source::parse(e)?;
                let path = place.path(&s);
                let sum = match (&s.kind, &s.fragment) {
                    (Kind::Git, Some((k, v))) if k != "branch" => {
                        let mut child = git(&path).args(["archive", "--format", "tar", v]).stdout(Stdio::piped()).stderr(Stdio::null()).spawn().context("running git")?;
                        let sum = hash(kind, child.stdout.take().unwrap())?;
                        if !child.wait()?.success() {
                            bail!("{}: {v} isn't in the repository", s.name);
                        }
                        sum
                    }
                    (Kind::Git, _) => "SKIP".into(),
                    _ if [".sig", ".sign", ".asc"].iter().any(|x| s.name.ends_with(x)) => "SKIP".into(),
                    _ => hash(kind, std::fs::File::open(&path).with_context(|| format!("{}: not fetched", s.name))?)?,
                };
                lines.push(format!("'{sum}'"));
            }
            out += &format!("{head}{})\n", lines.join(&format!("\n{}", " ".repeat(head.len()))));
        }
    }
    Ok(out)
}

fn hash(kind: &str, mut data: impl Read) -> Result<String> {
    use blake2::Blake2b512;
    use md5::Md5;
    use sha1::Sha1;
    use sha2::{Digest, Sha224, Sha256, Sha384, Sha512};
    fn run<D: Digest>(data: &mut impl Read) -> Result<String> {
        let mut h = D::new();
        let mut buf = vec![0u8; 1 << 16];
        loop {
            let n = data.read(&mut buf)?;
            if n == 0 {
                break;
            }
            h.update(&buf[..n]);
        }
        Ok(h.finalize().iter().map(|b| format!("{b:02x}")).collect())
    }
    match kind {
        "md5" => run::<Md5>(&mut data),
        "sha1" => run::<Sha1>(&mut data),
        "sha224" => run::<Sha224>(&mut data),
        "sha256" => run::<Sha256>(&mut data),
        "sha384" => run::<Sha384>(&mut data),
        "sha512" => run::<Sha512>(&mut data),
        "b2" => run::<Blake2b512>(&mut data),
        other => bail!("no {other} checksums"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    #[test]
    fn reads_source_entries() {
        let s = Source::parse("git+https://github.com/systemd/systemd#tag=v262.2?signed").unwrap();
        assert_eq!((s.name.as_str(), s.url.as_str(), &s.kind, s.signed), ("systemd", "https://github.com/systemd/systemd", &Kind::Git, true));
        assert_eq!(s.fragment, Some(("tag".into(), "v262.2".into())));
        let s = Source::parse("gnulib::git+https://git.savannah.gnu.org/git/gnulib.git?signed#commit=abc").unwrap();
        assert_eq!((s.name.as_str(), s.signed, s.fragment), ("gnulib", true, Some(("commit".into(), "abc".into()))));
        let s = Source::parse("https://example.org/a/x-1.0.tar.gz.sig").unwrap();
        assert_eq!((s.name.as_str(), &s.kind, s.signs()), ("x-1.0.tar.gz.sig", &Kind::Url, Some("x-1.0.tar.gz")));
        let s = Source::parse("fix.patch::https://example.org/commit/abc.patch").unwrap();
        assert_eq!((s.name.as_str(), s.url.as_str()), ("fix.patch", "https://example.org/commit/abc.patch"));
        assert_eq!(Source::parse("udev-hook").unwrap().kind, Kind::Local);
        assert!(Source::parse("svn+https://example.org/x").is_err());
    }

    #[test]
    fn hashes() {
        assert_eq!(hash("sha256", &b"abc"[..]).unwrap(), "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad");
        assert_eq!(hash("md5", &b"abc"[..]).unwrap(), "900150983cd24fb0d6963f7d28e17f72");
        assert!(hash("b2", &b"abc"[..]).unwrap().starts_with("ba80a53f981c4d0d"));
    }

    #[test]
    fn a_cached_file_with_a_wrong_checksum_is_fetched_again() {
        let root = std::env::temp_dir().join(format!("package-build-cache-{}", std::process::id()));
        let (dir, cache) = (root.join("dir"), root.join("cache"));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::create_dir_all(&cache).unwrap();
        let server = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}/a.txt", server.local_addr().unwrap());
        std::thread::spawn(move || {
            let (mut c, _) = server.accept().unwrap();
            let _ = c.read(&mut [0; 4096]);
            c.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 3\r\nConnection: close\r\n\r\nabc").unwrap();
        });
        let sum = hash("sha256", &b"abc"[..]).unwrap();
        let b = BuildFile { fields: vec![("source".into(), url), ("sha256sums".into(), sum)], ..Default::default() };
        let place = Place { dir: &dir, cache: &cache };
        std::fs::write(cache.join("a.txt"), "a robot check").unwrap();
        fetch(&b, "x86_64", &place, false).unwrap();
        assert_eq!(std::fs::read_to_string(cache.join("a.txt")).unwrap(), "abc");
        verify(&b, "x86_64", &place).unwrap();
        std::fs::write(dir.join("a.txt"), "mine").unwrap();
        fetch(&b, "x86_64", &place, false).unwrap();
        assert_eq!(std::fs::read_to_string(dir.join("a.txt")).unwrap(), "mine");
        assert!(verify(&b, "x86_64", &place).is_err());
        std::fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn signatures_need_a_listed_key() {
        let fpr = "63CDA1E5D3FC22B998D20DD6327F26951A015CC4";
        let ok = format!("[GNUPG:] NEWSIG\n[GNUPG:] GOODSIG 327F26951A015CC4 Someone\n[GNUPG:] VALIDSIG AAAA 2026-01-01 1 0 4 0 1 10 00 {fpr}\n[GNUPG:] TRUST_UNDEFINED 0 pgp\n");
        assert!(signature(&ok, &[fpr.to_string()]).is_ok());
        assert!(signature(&ok, &["FFFF".to_string()]).unwrap_err().contains("doesn't list"));
        assert!(signature(&ok, &[]).is_err(), "an unlisted key must at least be trusted");
        assert!(signature("[GNUPG:] NEWSIG\n[GNUPG:] BADSIG 327F Someone\n", &[fpr.to_string()]).is_err());
        assert!(signature("", &[fpr.to_string()]).unwrap_err().contains("no signature"));
    }
}
