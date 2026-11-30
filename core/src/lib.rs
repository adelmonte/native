//! native's engine: the database, repos, resolver and transactions. The
//! `native` command and the `native-tui` browser are built on it.

/// println! that never fails: a closed pipe mustn't stop a transaction half way.
#[macro_export]
macro_rules! out {
    ($($t:tt)*) => {{
        use std::io::Write as _;
        let _ = writeln!(std::io::stdout(), $($t)*);
    }};
}

/// eprintln! that never fails.
#[macro_export]
macro_rules! err {
    ($($t:tt)*) => {{
        use std::io::Write as _;
        let _ = writeln!(std::io::stderr(), $($t)*);
    }};
}

pub mod apps;
pub mod aur;
pub mod check;
pub mod config;
pub mod db;
pub mod fetch;
pub mod graph;
pub mod hooks;
pub mod log;
pub mod pacconf;
pub mod pacman;
pub mod pkgfile;
pub mod pkginfo;
pub mod resolve;
pub mod syncdb;
pub mod tx;
pub mod ui;
pub mod version;

pub fn running_as_root() -> bool {
    use std::os::unix::fs::MetadataExt;
    std::fs::metadata("/proc/self").is_ok_and(|m| m.uid() == 0)
}
