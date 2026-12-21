//! Packages asked for before the build server had published them. The
//! update that first finds one published installs it.

use std::path::{Path, PathBuf};

fn path(root: &Path) -> PathBuf {
    root.join("var/lib/native/waiting")
}

pub fn list(root: &Path) -> Vec<String> {
    std::fs::read_to_string(path(root)).unwrap_or_default().lines().map(|l| l.trim().to_string()).filter(|l| !l.is_empty()).collect()
}

fn write(root: &Path, names: &[String]) -> std::io::Result<()> {
    if names.is_empty() {
        return match std::fs::remove_file(path(root)) {
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(e),
            _ => Ok(()),
        };
    }
    std::fs::write(path(root), names.join("\n") + "\n")
}

pub fn add(root: &Path, names: &[String]) -> std::io::Result<()> {
    let mut all = list(root);
    for n in names {
        if !all.contains(n) {
            all.push(n.clone());
        }
    }
    write(root, &all)
}

/// Forget the names `gone` says yes to; nothing is written when none goes.
pub fn forget(root: &Path, gone: impl Fn(&str) -> bool) -> std::io::Result<()> {
    let all = list(root);
    let keep: Vec<String> = all.iter().filter(|n| !gone(n)).cloned().collect();
    if keep.len() == all.len() { Ok(()) } else { write(root, &keep) }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_name_waits_once_until_forgotten() {
        let root = std::env::temp_dir().join(format!("native-waiting-{}", std::process::id()));
        std::fs::create_dir_all(root.join("var/lib/native")).unwrap();
        add(&root, &["a".into(), "b".into()]).unwrap();
        add(&root, &["a".into()]).unwrap();
        assert_eq!(list(&root), ["a", "b"]);
        forget(&root, |n| n == "a").unwrap();
        assert_eq!(list(&root), ["b"]);
        forget(&root, |_| true).unwrap();
        assert!(!path(&root).exists());
        std::fs::remove_dir_all(&root).unwrap();
    }
}
