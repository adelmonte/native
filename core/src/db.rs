//! The local database: installed packages, their files and relations, notes
//! and the history of every change. One SQLite file.

use crate::pacman::LogEntry;
use crate::pkginfo::Package;
use crate::version::vercmp;
use anyhow::{Context, Result, bail};
use rusqlite::{Connection, OpenFlags, OptionalExtension, params};
use std::collections::BTreeMap;
use std::path::Path;

const SCHEMA_VERSION: i64 = 2;

const SCHEMA: &str = "
CREATE TABLE meta (key TEXT PRIMARY KEY, value TEXT NOT NULL);
CREATE TABLE packages (
    name TEXT PRIMARY KEY,
    version TEXT NOT NULL,
    base TEXT NOT NULL,
    description TEXT NOT NULL,
    url TEXT NOT NULL,
    arch TEXT NOT NULL,
    build_date INTEGER NOT NULL,
    install_date INTEGER NOT NULL,
    packager TEXT NOT NULL,
    size INTEGER NOT NULL,
    explicit INTEGER NOT NULL,
    repo TEXT NOT NULL
);
-- depends, optdepends, provides, conflicts, replaces, groups, licenses
CREATE TABLE relations (
    package TEXT NOT NULL REFERENCES packages(name) ON DELETE CASCADE,
    kind TEXT NOT NULL,
    value TEXT NOT NULL
);
CREATE INDEX relations_package ON relations(package);
CREATE TABLE files (
    package TEXT NOT NULL REFERENCES packages(name) ON DELETE CASCADE,
    path TEXT NOT NULL
);
CREATE INDEX files_path ON files(path);
CREATE INDEX files_package ON files(package);
CREATE TABLE backup (
    package TEXT NOT NULL REFERENCES packages(name) ON DELETE CASCADE,
    path TEXT NOT NULL,
    hash TEXT NOT NULL
);
-- Kept when the package is removed, so a reinstall gets its note back.
CREATE TABLE notes (
    package TEXT PRIMARY KEY,
    note TEXT NOT NULL,
    updated INTEGER NOT NULL
);
CREATE TABLE history (
    id INTEGER PRIMARY KEY,
    time INTEGER NOT NULL,
    action TEXT NOT NULL,
    package TEXT NOT NULL,
    old_version TEXT,
    new_version TEXT,
    source TEXT NOT NULL
);
CREATE INDEX history_package ON history(package);
";

/// Each step from one schema version to the next, applied in order.
const MIGRATIONS: &[(i64, &str)] = &[(
    2,
    "
ALTER TABLE history ADD COLUMN tx INTEGER;
-- For removals: whether it had been installed explicitly, so undo can restore that.
ALTER TABLE history ADD COLUMN explicit INTEGER;
-- One row per native transaction; 'running' left behind means it was interrupted.
CREATE TABLE transactions (
    id INTEGER PRIMARY KEY,
    started INTEGER NOT NULL,
    finished INTEGER,
    status TEXT NOT NULL,
    command TEXT NOT NULL,
    planned TEXT NOT NULL
);
CREATE TABLE holds (
    package TEXT PRIMARY KEY,
    reason TEXT NOT NULL,
    since INTEGER NOT NULL
);
",
)];

/// (action, package, old version, new version, was explicit)
pub type Change = (String, String, Option<String>, Option<String>, bool);

/// One native transaction and what it changed.
#[derive(Debug)]
pub struct TxRecord {
    pub id: i64,
    pub status: String,
    pub command: String,
    pub planned: Vec<String>,
    /// In order.
    pub changes: Vec<Change>,
}

pub struct Db {
    /// The transaction being recorded, if any.
    tx: Option<i64>,
    conn: Connection,
}

/// What a sync changed.
#[derive(Debug, Default)]
pub struct SyncReport {
    pub installed: usize,
    pub upgraded: usize,
    pub downgraded: usize,
    pub reinstalled: usize,
    pub removed: usize,
    pub reason_changed: usize,
}

impl SyncReport {
    pub fn changed(&self) -> bool {
        self.installed + self.upgraded + self.downgraded + self.reinstalled + self.removed + self.reason_changed > 0
    }
}

pub struct HistoryRow {
    pub time: String,
    pub action: String,
    pub package: String,
    pub old_version: Option<String>,
    pub new_version: Option<String>,
}

const KINDS: [&str; 7] = ["depends", "optdepends", "provides", "conflicts", "replaces", "groups", "licenses"];

fn now() -> i64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs() as i64).unwrap_or(0)
}

impl Db {
    /// Open for reading. Fails with a hint if the database doesn't exist yet.
    pub fn open(path: &Path) -> Result<Db> {
        if !path.exists() {
            bail!("no native database at {} yet; run `sudo native sync` first", path.display());
        }
        let conn = Connection::open_with_flags(path, OpenFlags::SQLITE_OPEN_READ_ONLY)?;
        let db = Db { conn, tx: None };
        db.check_version()?;
        Ok(db)
    }

    /// Open for writing, creating the database and its directory if needed.
    pub fn open_rw(path: &Path) -> Result<Db> {
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir).with_context(|| format!("creating {}", dir.display()))?;
        }
        let conn = Connection::open(path).with_context(|| format!("opening {}", path.display()))?;
        // A rollback journal, not WAL: readers without write access to the
        // directory (every user running `native list`) can open it.
        conn.pragma_update(None, "journal_mode", "DELETE")?;
        conn.pragma_update(None, "foreign_keys", "ON")?;
        let has_meta: bool =
            conn.query_row("SELECT count(*) FROM sqlite_master WHERE name = 'meta'", [], |r| r.get::<_, i64>(0))? > 0;
        if !has_meta {
            conn.execute_batch(SCHEMA)?;
            conn.execute("INSERT INTO meta VALUES ('schema', '1')", [])?;
        }
        let mut v: i64 = conn.query_row("SELECT value FROM meta WHERE key = 'schema'", [], |r| r.get::<_, String>(0))?.parse().unwrap_or(0);
        for (to, sql) in MIGRATIONS {
            if v < *to {
                let tx = conn.unchecked_transaction()?;
                tx.execute_batch(sql)?;
                tx.execute("UPDATE meta SET value = ?1 WHERE key = 'schema'", [to.to_string()])?;
                tx.commit()?;
                v = *to;
            }
        }
        let db = Db { conn, tx: None };
        db.check_version()?;
        Ok(db)
    }

    fn check_version(&self) -> Result<()> {
        let v: String = self.conn.query_row("SELECT value FROM meta WHERE key = 'schema'", [], |r| r.get(0))?;
        if v.parse::<i64>().unwrap_or(0) != SCHEMA_VERSION {
            bail!("database schema {v} is not the {SCHEMA_VERSION} this native understands");
        }
        Ok(())
    }

    /// Make the packages table match `pkgs` (what pacman has installed now),
    /// recording each difference in the history.
    pub fn sync(&mut self, pkgs: &[Package], source: &str) -> Result<SyncReport> {
        let old: BTreeMap<String, (String, i64, bool)> = {
            let mut st = self.conn.prepare("SELECT name, version, install_date, explicit FROM packages")?;
            st.query_map([], |r| Ok((r.get(0)?, (r.get(1)?, r.get(2)?, r.get(3)?))))?.collect::<Result<_, _>>()?
        };
        let mut report = SyncReport::default();
        let t = now();
        // The first sync is a snapshot of what's already there, not a list of
        // installs; pacman.log has the real history.
        let baseline = old.is_empty();
        let tx = self.conn.transaction()?;
        {
            let mut hist = tx.prepare(
                "INSERT INTO history (time, action, package, old_version, new_version, source) VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
            )?;
            for p in pkgs {
                let action = match old.get(&p.name) {
                    None => {
                        report.installed += 1;
                        Some(("installed", None))
                    }
                    Some((v, date, explicit)) => match vercmp(&p.version, v) {
                        std::cmp::Ordering::Greater => {
                            report.upgraded += 1;
                            Some(("upgraded", Some(v.clone())))
                        }
                        std::cmp::Ordering::Less => {
                            report.downgraded += 1;
                            Some(("downgraded", Some(v.clone())))
                        }
                        // Same version, newer install date: reinstalled (a forge rebuild).
                        _ if *date != p.install_date => {
                            report.reinstalled += 1;
                            Some(("reinstalled", Some(v.clone())))
                        }
                        _ if *explicit != p.explicit => {
                            report.reason_changed += 1;
                            Some((if p.explicit { "marked explicit" } else { "marked dependency" }, Some(v.clone())))
                        }
                        _ => None,
                    },
                };
                let Some((action, old_version)) = action else { continue };
                if !baseline {
                    let when = if action.starts_with("marked") || p.install_date == 0 { t } else { p.install_date };
                    hist.execute(params![when, action, p.name, old_version, p.version, source])?;
                }
                tx.execute("DELETE FROM packages WHERE name = ?1", [&p.name])?;
                insert_package(&tx, p)?;
            }
            let current: std::collections::BTreeSet<&str> = pkgs.iter().map(|p| p.name.as_str()).collect();
            for (name, (v, _, _)) in &old {
                if !current.contains(name.as_str()) {
                    report.removed += 1;
                    hist.execute(params![t, "removed", name, v, Option::<String>::None, source])?;
                    tx.execute("DELETE FROM packages WHERE name = ?1", [name])?;
                }
            }
        }
        tx.execute("INSERT OR REPLACE INTO meta VALUES ('last_sync', ?1)", [t.to_string()])?;
        tx.commit()?;
        Ok(report)
    }

    /// Fill an empty history from pacman.log, so `native history` reaches back
    /// before native existed. Returns how many entries were added.
    pub fn import_log(&mut self, entries: &[LogEntry]) -> Result<usize> {
        let n: i64 = self.conn.query_row("SELECT count(*) FROM history WHERE source = 'pacman.log'", [], |r| r.get(0))?;
        if n > 0 {
            return Ok(0);
        }
        let tx = self.conn.transaction()?;
        {
            let mut st = tx.prepare(
                "INSERT INTO history (time, action, package, old_version, new_version, source)
                 VALUES (coalesce(unixepoch(?1), 0), ?2, ?3, ?4, ?5, 'pacman.log')",
            )?;
            for e in entries {
                st.execute(params![iso_offset(&e.time), e.action, e.package, e.old, e.new])?;
            }
        }
        tx.commit()?;
        Ok(entries.len())
    }

    pub fn packages(&self) -> Result<Vec<Package>> {
        let mut st = self.conn.prepare(
            "SELECT name, version, base, description, url, arch, build_date, install_date, packager, size, explicit, repo
             FROM packages ORDER BY name",
        )?;
        let mut pkgs: Vec<Package> = st.query_map([], row_package)?.collect::<Result<_, _>>()?;
        let mut rel = self.conn.prepare("SELECT package, kind, value FROM relations ORDER BY rowid")?;
        let mut by: BTreeMap<String, Vec<(String, String)>> = BTreeMap::new();
        for r in rel.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?, r.get::<_, String>(2)?)))? {
            let (p, k, v) = r?;
            by.entry(p).or_default().push((k, v));
        }
        let mut bk = self.conn.prepare("SELECT package, path, hash FROM backup ORDER BY rowid")?;
        let mut backups: BTreeMap<String, Vec<(String, String)>> = BTreeMap::new();
        for r in bk.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?, r.get::<_, String>(2)?)))? {
            let (p, f, h) = r?;
            backups.entry(p).or_default().push((f, h));
        }
        for p in &mut pkgs {
            for (k, v) in by.remove(&p.name).unwrap_or_default() {
                relation_list(p, &k).push(v);
            }
            p.backup = backups.remove(&p.name).unwrap_or_default();
        }
        // File lists are left out (they're large); `package` has them.
        Ok(pkgs)
    }

    /// One package with its relations, files and config files.
    pub fn package(&self, name: &str) -> Result<Option<Package>> {
        let mut st = self.conn.prepare(
            "SELECT name, version, base, description, url, arch, build_date, install_date, packager, size, explicit, repo
             FROM packages WHERE name = ?1",
        )?;
        let Some(mut p) = st.query_row([name], row_package).optional()? else { return Ok(None) };
        let mut rel = self.conn.prepare("SELECT kind, value FROM relations WHERE package = ?1 ORDER BY rowid")?;
        for r in rel.query_map([name], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))? {
            let (k, v) = r?;
            relation_list(&mut p, &k).push(v);
        }
        let mut f = self.conn.prepare("SELECT path FROM files WHERE package = ?1 ORDER BY rowid")?;
        p.files = f.query_map([name], |r| r.get(0))?.collect::<Result<_, _>>()?;
        let mut b = self.conn.prepare("SELECT path, hash FROM backup WHERE package = ?1 ORDER BY rowid")?;
        p.backup = b.query_map([name], |r| Ok((r.get(0)?, r.get(1)?)))?.collect::<Result<_, _>>()?;
        Ok(Some(p))
    }

    /// Packages that own `path` (relative to /, no leading slash).
    pub fn owners(&self, path: &str) -> Result<Vec<String>> {
        let mut st = self.conn.prepare("SELECT DISTINCT package FROM files WHERE path = ?1 OR path = ?1 || '/'")?;
        Ok(st.query_map([path], |r| r.get(0))?.collect::<Result<_, _>>()?)
    }

    pub fn note(&self, package: &str) -> Result<Option<String>> {
        Ok(self.conn.query_row("SELECT note FROM notes WHERE package = ?1", [package], |r| r.get(0)).optional()?)
    }

    pub fn notes(&self) -> Result<BTreeMap<String, String>> {
        let mut st = self.conn.prepare("SELECT package, note FROM notes")?;
        Ok(st.query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?.collect::<Result<_, _>>()?)
    }

    /// Say which repo a package came from, when that wasn't known (pacman installed it).
    pub fn set_repo(&self, package: &str, repo: &str) -> Result<()> {
        self.conn.execute("UPDATE packages SET repo = ?2 WHERE name = ?1 AND repo = ''", params![package, repo])?;
        Ok(())
    }

    pub fn set_note(&mut self, package: &str, note: &str) -> Result<()> {
        self.conn.execute("INSERT OR REPLACE INTO notes VALUES (?1, ?2, ?3)", params![package, note, now()])?;
        Ok(())
    }

    pub fn clear_note(&mut self, package: &str) -> Result<bool> {
        Ok(self.conn.execute("DELETE FROM notes WHERE package = ?1", [package])? > 0)
    }

    /// Newest first. `package` filters to one package.
    pub fn history(&self, package: Option<&str>, limit: usize) -> Result<Vec<HistoryRow>> {
        let mut st = self.conn.prepare(
            "SELECT strftime('%Y-%m-%d %H:%M', time, 'unixepoch', 'localtime'), action, package, old_version, new_version
             FROM history WHERE ?1 IS NULL OR package = ?1 ORDER BY time DESC, id DESC LIMIT ?2",
        )?;
        let rows = st.query_map(params![package, limit as i64], |r| {
            Ok(HistoryRow { time: r.get(0)?, action: r.get(1)?, package: r.get(2)?, old_version: r.get(3)?, new_version: r.get(4)? })
        })?;
        Ok(rows.collect::<Result<_, _>>()?)
    }

    /// When native last changed something, and how many packages that touched.
    pub fn last_change(&self) -> Result<Option<(i64, i64)>> {
        Ok(self
            .conn
            .query_row(
                "SELECT max(time), count(*) FROM history WHERE tx = (SELECT max(tx) FROM history WHERE tx IS NOT NULL)",
                [],
                |r| Ok((r.get::<_, Option<i64>>(0)?, r.get::<_, i64>(1)?)),
            )
            .optional()?
            .and_then(|(t, n)| t.map(|t| (t, n))))
    }

    /// Record one installed (or upgraded) package and its history entry.
    /// Replace a package's record without adding history (its file list grew).
    pub fn update_record(&mut self, p: &Package) -> Result<()> {
        let tx = self.conn.transaction()?;
        tx.execute("DELETE FROM packages WHERE name = ?1", [&p.name])?;
        insert_package(&tx, p)?;
        tx.commit()?;
        Ok(())
    }

    pub fn record_install(&mut self, p: &Package, action: &str, old_version: Option<&str>) -> Result<()> {
        let tx = self.conn.transaction()?;
        tx.execute("DELETE FROM packages WHERE name = ?1", [&p.name])?;
        insert_package(&tx, p)?;
        tx.execute(
            "INSERT INTO history (time, action, package, old_version, new_version, source, tx, explicit) VALUES (?1, ?2, ?3, ?4, ?5, 'native', ?6, ?7)",
            params![now(), action, p.name, old_version, p.version, self.tx, p.explicit],
        )?;
        tx.commit()?;
        Ok(())
    }

    /// Change why a package is installed, and say so in the history.
    pub fn set_explicit(&mut self, name: &str, explicit: bool) -> Result<()> {
        let tx = self.conn.transaction()?;
        let version: String = tx.query_row("SELECT version FROM packages WHERE name = ?1", [name], |r| r.get(0))?;
        tx.execute("UPDATE packages SET explicit = ?2 WHERE name = ?1", params![name, explicit])?;
        tx.execute(
            "INSERT INTO history (time, action, package, old_version, new_version, source, explicit) VALUES (?1, ?2, ?3, ?4, ?4, 'native', ?5)",
            params![now(), if explicit { "marked explicit" } else { "marked dependency" }, name, version, explicit],
        )?;
        tx.commit()?;
        Ok(())
    }

    pub fn record_remove(&mut self, name: &str, version: &str, explicit: bool) -> Result<()> {
        let txid = self.tx;
        let tx = self.conn.transaction()?;
        tx.execute("DELETE FROM packages WHERE name = ?1", [name])?;
        tx.execute(
            "INSERT INTO history (time, action, package, old_version, new_version, source, tx, explicit) VALUES (?1, 'removed', ?2, ?3, NULL, 'native', ?4, ?5)",
            params![now(), name, version, txid, explicit],
        )?;
        tx.commit()?;
        Ok(())
    }

    /// Every file path and the package that owns it.
    /// Start recording a transaction. Any earlier one still marked running
    /// was interrupted.
    pub fn begin_tx(&mut self, command: &str, planned: &[String]) -> Result<()> {
        self.conn.execute("UPDATE transactions SET status = 'interrupted' WHERE status = 'running'", [])?;
        self.conn.execute(
            "INSERT INTO transactions (started, status, command, planned) VALUES (?1, 'running', ?2, ?3)",
            params![now(), command, planned.join(" ")],
        )?;
        self.tx = Some(self.conn.last_insert_rowid());
        Ok(())
    }

    pub fn finish_tx(&mut self) -> Result<()> {
        if let Some(id) = self.tx.take() {
            self.conn.execute("UPDATE transactions SET status = 'done', finished = ?1 WHERE id = ?2", params![now(), id])?;
        }
        Ok(())
    }

    /// A transaction that started and never finished (power loss, a crash).
    pub fn interrupted(&self) -> Result<Option<TxRecord>> {
        let id: Option<i64> = self.conn.query_row("SELECT id FROM transactions WHERE status = 'running' ORDER BY id DESC LIMIT 1", [], |r| r.get(0)).optional()?;
        id.map(|id| self.transaction(id)).transpose()
    }

    /// The most recent transaction, finished or not.
    pub fn last_tx(&self) -> Result<Option<TxRecord>> {
        let id: Option<i64> = self.conn.query_row("SELECT max(id) FROM transactions", [], |r| r.get(0))?;
        id.map(|id| self.transaction(id)).transpose()
    }

    fn transaction(&self, id: i64) -> Result<TxRecord> {
        let (status, command, planned): (String, String, String) =
            self.conn.query_row("SELECT status, command, planned FROM transactions WHERE id = ?1", [id], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?;
        let mut st = self.conn.prepare("SELECT action, package, old_version, new_version, coalesce(explicit, 1) FROM history WHERE tx = ?1 ORDER BY id")?;
        let changes = st.query_map([id], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)))?.collect::<Result<_, _>>()?;
        Ok(TxRecord { id, status, command, planned: planned.split_whitespace().map(String::from).collect(), changes })
    }

    pub fn holds(&self) -> Result<BTreeMap<String, String>> {
        let mut st = self.conn.prepare("SELECT package, reason FROM holds")?;
        let rows = st.query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?;
        Ok(rows.collect::<Result<_, _>>()?)
    }

    pub fn hold(&mut self, package: &str, reason: &str) -> Result<()> {
        self.conn.execute("INSERT OR REPLACE INTO holds VALUES (?1, ?2, ?3)", params![package, reason, now()])?;
        Ok(())
    }

    pub fn unhold(&mut self, package: &str) -> Result<bool> {
        Ok(self.conn.execute("DELETE FROM holds WHERE package = ?1", [package])? > 0)
    }

    /// Every path and all the packages that list it (directories are shared).
    /// `package` no longer owns `path` (another package overwrote it).
    pub fn disown(&self, package: &str, path: &str) -> Result<()> {
        self.conn.execute("DELETE FROM files WHERE package = ?1 AND path = ?2", params![package, path])?;
        Ok(())
    }

    pub fn file_owners(&self) -> Result<std::collections::HashMap<String, Vec<String>>> {
        let mut st = self.conn.prepare("SELECT path, package FROM files")?;
        let mut map: std::collections::HashMap<String, Vec<String>> = std::collections::HashMap::new();
        for row in st.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))? {
            let (path, pkg) = row?;
            map.entry(path).or_default().push(pkg);
        }
        Ok(map)
    }

    pub fn last_sync(&self) -> Result<Option<String>> {
        Ok(self
            .conn
            .query_row(
                "SELECT strftime('%Y-%m-%d %H:%M', value, 'unixepoch', 'localtime') FROM meta WHERE key = 'last_sync'",
                [],
                |r| r.get(0),
            )
            .optional()?)
    }
}

fn insert_package(tx: &rusqlite::Transaction, p: &Package) -> Result<()> {
    tx.execute(
        "INSERT INTO packages VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12)",
        params![p.name, p.version, p.base, p.description, p.url, p.arch, p.build_date, p.install_date, p.packager, p.size, p.explicit, p.repo],
    )?;
    let mut rel = tx.prepare_cached("INSERT INTO relations VALUES (?1, ?2, ?3)")?;
    for kind in KINDS {
        let mut q = p.clone();
        for v in relation_list(&mut q, kind).iter() {
            rel.execute(params![p.name, kind, v])?;
        }
    }
    let mut f = tx.prepare_cached("INSERT INTO files VALUES (?1, ?2)")?;
    for path in &p.files {
        f.execute(params![p.name, path])?;
    }
    let mut b = tx.prepare_cached("INSERT INTO backup VALUES (?1, ?2, ?3)")?;
    for (path, hash) in &p.backup {
        b.execute(params![p.name, path, hash])?;
    }
    Ok(())
}

fn row_package(r: &rusqlite::Row) -> rusqlite::Result<Package> {
    Ok(Package {
        name: r.get(0)?,
        version: r.get(1)?,
        base: r.get(2)?,
        description: r.get(3)?,
        url: r.get(4)?,
        arch: r.get(5)?,
        build_date: r.get(6)?,
        install_date: r.get(7)?,
        packager: r.get(8)?,
        size: r.get(9)?,
        explicit: r.get(10)?,
        repo: r.get(11)?,
        ..Default::default()
    })
}

fn relation_list<'a>(p: &'a mut Package, kind: &str) -> &'a mut Vec<String> {
    match kind {
        "depends" => &mut p.depends,
        "optdepends" => &mut p.optdepends,
        "provides" => &mut p.provides,
        "conflicts" => &mut p.conflicts,
        "replaces" => &mut p.replaces,
        "groups" => &mut p.groups,
        _ => &mut p.licenses,
    }
}

/// pacman.log writes offsets as -0500; SQLite wants -05:00.
fn iso_offset(t: &str) -> String {
    let b = t.as_bytes();
    if b.len() > 5 && (b[b.len() - 5] == b'+' || b[b.len() - 5] == b'-') && t[t.len() - 4..].bytes().all(|c| c.is_ascii_digit()) {
        format!("{}:{}", &t[..t.len() - 2], &t[t.len() - 2..])
    } else {
        t.to_string()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn readable_without_write_access_to_its_directory() {
        use std::os::unix::fs::PermissionsExt;
        let dir = std::env::temp_dir().join(format!("native-db-ro-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let path = dir.join("native.db");
        Db::open_rw(&path).unwrap().sync(&[pkg("a", "1", &[])], "pacman").unwrap();
        std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o555)).unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o444)).unwrap();
        let r = Db::open(&path).and_then(|db| db.packages());
        std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o755)).unwrap();
        let _ = std::fs::remove_dir_all(&dir);
        assert_eq!(r.unwrap().len(), 1);
    }

    #[test]
    fn a_wal_database_is_converted() {
        let dir = std::env::temp_dir().join(format!("native-db-wal-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let path = dir.join("native.db");
        drop(Db::open_rw(&path).unwrap());
        Connection::open(&path).unwrap().pragma_update(None, "journal_mode", "WAL").unwrap();
        drop(Db::open_rw(&path).unwrap());
        let mode: String = Connection::open(&path).unwrap().query_row("PRAGMA journal_mode", [], |r| r.get(0)).unwrap();
        let _ = std::fs::remove_dir_all(&dir);
        assert_eq!(mode, "delete");
    }

    fn pkg(name: &str, version: &str, deps: &[&str]) -> Package {
        Package {
            name: name.into(),
            version: version.into(),
            base: name.into(),
            install_date: 100,
            explicit: true,
            depends: deps.iter().map(|d| d.to_string()).collect(),
            files: vec![format!("usr/bin/{name}")],
            ..Default::default()
        }
    }

    #[test]
    fn sync_records_history() {
        let dir = std::env::temp_dir().join(format!("native-db-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let mut db = Db::open_rw(&dir.join("native.db")).unwrap();
        let r = db.sync(&[pkg("a", "1.0-1", &["b"]), pkg("b", "2.0-1", &[])], "test").unwrap();
        assert_eq!((r.installed, r.removed), (2, 0));
        let r = db.sync(&[pkg("a", "1.1-1", &["b"])], "test").unwrap();
        assert_eq!((r.upgraded, r.removed), (1, 1));
        let a = db.package("a").unwrap().unwrap();
        assert_eq!(a.version, "1.1-1");
        assert_eq!(a.depends, ["b"]);
        assert_eq!(db.owners("usr/bin/a").unwrap(), ["a"]);
        db.set_note("a", "testing").unwrap();
        db.sync(&[], "test").unwrap();
        assert_eq!(db.note("a").unwrap().as_deref(), Some("testing"));
        let h = db.history(Some("a"), 10).unwrap();
        assert_eq!(h.iter().map(|r| r.action.as_str()).collect::<Vec<_>>(), ["removed", "upgraded"]);
        assert!(!db.sync(&[], "test").unwrap().changed());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn log_offsets() {
        assert_eq!(iso_offset("2026-11-24T17:30:59-0500"), "2026-11-24T17:30:59-05:00");
        assert_eq!(iso_offset("2026-11-24T17:30:59+0100"), "2026-11-24T17:30:59+01:00");
    }
}
