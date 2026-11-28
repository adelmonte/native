//! /var/log/native.log: what every transaction did, with the output of
//! install scripts and hooks and every warning, the way pacman.log kept it.
//! Nothing is written until a transaction opens the log.

use std::io::Write;
use std::path::Path;
use std::sync::Mutex;

static LOG: Mutex<Option<std::fs::File>> = Mutex::new(None);

/// Start logging to `path` (empty: don't log). A log that can't be opened
/// is reported once and otherwise ignored: it never stops a transaction.
pub fn open(path: &Path) {
    if path.as_os_str().is_empty() {
        return;
    }
    if let Some(dir) = path.parent() {
        let _ = std::fs::create_dir_all(dir);
    }
    use std::os::unix::fs::OpenOptionsExt;
    match std::fs::OpenOptions::new().create(true).append(true).mode(0o644).open(path) {
        Ok(f) => *LOG.lock().unwrap_or_else(|e| e.into_inner()) = Some(f),
        Err(e) => crate::err!("native: can't write the log {}: {e}", path.display()),
    }
}

/// One line, `[time] [TAG] message`, colors stripped.
pub fn write(tag: &str, msg: &str) {
    let mut guard = LOG.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(f) = guard.as_mut() {
        for line in strip(msg).lines() {
            let _ = writeln!(f, "[{}] [{tag}] {line}", timestamp());
        }
    }
}

fn strip(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut esc = false;
    for ch in s.chars() {
        match (esc, ch) {
            (false, '\x1b') => esc = true,
            (true, 'm') => esc = false,
            (true, _) => {}
            _ => out.push(ch),
        }
    }
    out
}

/// Local time as 2026-11-28T13:05:09-0500, as pacman writes it.
fn timestamp() -> String {
    // SAFETY: time() with a null pointer; localtime_r fills `tm`; strftime
    // writes at most buf.len() bytes and returns how many.
    unsafe {
        let t = libc::time(std::ptr::null_mut());
        let mut tm: libc::tm = std::mem::zeroed();
        libc::localtime_r(&t, &mut tm);
        let mut buf = [0u8; 32];
        let n = libc::strftime(buf.as_mut_ptr().cast(), buf.len(), c"%Y-%m-%dT%H:%M:%S%z".as_ptr(), &tm);
        String::from_utf8_lossy(&buf[..n]).into_owned()
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn strips_colors() {
        assert_eq!(super::strip("\x1b[1;38;2;1;2;3mwarn\x1b[0m: x"), "warn: x");
    }
}
