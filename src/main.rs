mod config;
mod db;
mod fetch;
mod graph;
mod hooks;
mod pacconf;
mod pacman;
mod pkgfile;
mod pkginfo;
mod resolve;
mod syncdb;
mod tx;
mod version;

use anyhow::{Result, bail};
use clap::{Parser, Subcommand};
use db::Db;
use graph::Graph;
use config::{Config, in_root};
use std::io::IsTerminal;
use std::path::{Path, PathBuf};

#[derive(Parser)]
#[command(name = "native", version, about = "Package manager: notes, history and one CLI over what forge builds")]
struct Cli {
    /// The native database
    #[arg(long, env = "NATIVE_DB", default_value = "/var/lib/native/native.db", global = true)]
    db: PathBuf,
    /// pacman's local database, mirrored by `sync`
    #[arg(long, default_value = "/var/lib/pacman/local", global = true)]
    pacman_db: PathBuf,
    /// Act on the system installed under this directory instead of /
    #[arg(long, default_value = "/", global = true)]
    root: PathBuf,
    /// native's configuration
    #[arg(long, default_value = "/etc/native.toml", global = true)]
    config: PathBuf,
    #[command(subcommand)]
    cmd: Cmd,
}

#[derive(Subcommand)]
enum Cmd {
    /// Mirror what pacman has installed into native's database (the pacman hook runs this)
    Sync {
        #[arg(long)]
        quiet: bool,
        /// pacman's log, read once to fill the history
        #[arg(long, default_value = "/var/log/pacman.log")]
        log: PathBuf,
    },
    /// Install packages (and what they need) from the repos
    Install {
        #[arg(required = true)]
        packages: Vec<String>,
        #[command(flatten)]
        tx: TxArgs,
    },
    /// Remove packages and the dependencies only they needed
    Remove {
        #[arg(required = true)]
        packages: Vec<String>,
        /// Also remove what depends on them
        #[arg(long)]
        cascade: bool,
        /// Allow removing packages the system can't run without
        #[arg(long)]
        force: bool,
        #[command(flatten)]
        tx: TxArgs,
    },
    /// Refresh the repos and upgrade everything (also take same-version rebuilds)
    Update {
        /// Use the repo databases already downloaded
        #[arg(long)]
        no_refresh: bool,
        #[command(flatten)]
        tx: TxArgs,
    },
    /// Print /etc/pacman.conf converted to native.toml
    ImportPacmanConf {
        #[arg(default_value = "/etc/pacman.conf")]
        path: PathBuf,
    },
    /// List installed packages
    List {
        /// Only packages installed on purpose
        #[arg(long)]
        explicit: bool,
        /// Only packages installed as dependencies
        #[arg(long)]
        deps: bool,
        /// Dependencies nothing needs any more
        #[arg(long)]
        orphans: bool,
        /// Only packages with a note
        #[arg(long)]
        noted: bool,
        /// Only packages without a note
        #[arg(long)]
        unnoted: bool,
    },
    /// What a package is, its note, and who needs it
    Info { package: String },
    /// Why a package is installed: your note and what pulled it in
    Why { package: String },
    /// Show, set or clear the note on a package
    Note {
        package: String,
        /// The note; leave out to show the current one
        text: Vec<String>,
        #[arg(long, conflicts_with = "text")]
        clear: bool,
    },
    /// Files a package installed
    Files { package: String },
    /// Which package owns a file
    Owns { path: PathBuf },
    /// Every install, upgrade and removal, newest first
    History {
        package: Option<String>,
        /// How many entries
        #[arg(short = 'n', long, default_value_t = 30)]
        count: usize,
    },
}

#[derive(clap::Args)]
struct TxArgs {
    /// Show the plan and stop
    #[arg(short = 'n', long)]
    dry_run: bool,
    /// Don't ask before going ahead
    #[arg(short, long)]
    yes: bool,
}

fn main() {
    if let Err(e) = run(Cli::parse()) {
        eprintln!("native: {e:#}");
        std::process::exit(1);
    }
}

fn run(mut cli: Cli) -> Result<()> {
    cli.db = in_root(&cli.root, &cli.db);
    cli.pacman_db = in_root(&cli.root, &cli.pacman_db);
    match cli.cmd {
        Cmd::Install { ref packages, ref tx } => transact(&cli, tx, |cfg, installed| {
            let repo = fetch::cached(cfg, &cli.root).or_else(|_| fetch::refresh(cfg, &cli.root))?;
            resolve::install(installed, &repo, packages)
        }),
        Cmd::Remove { ref packages, cascade, force, ref tx } => transact(&cli, tx, |cfg, installed| resolve::remove(installed, packages, cascade, force, &cfg.protect)),
        Cmd::Update { no_refresh, ref tx } => transact(&cli, tx, |cfg, installed| {
            let repo = if no_refresh { fetch::cached(cfg, &cli.root)? } else { fetch::refresh(cfg, &cli.root)? };
            resolve::update(installed, &repo, &cfg.hold)
        }),
        Cmd::ImportPacmanConf { ref path } => {
            let text = std::fs::read_to_string(in_root(&cli.root, path))?;
            print!("{}", pacconf::to_native(&pacconf::parse(&text))?);
            Ok(())
        }
        Cmd::Sync { quiet, log } => {
            let log = in_root(&cli.root, &log);
            let pkgs = pacman::read_local(&cli.pacman_db)?;
            let mut db = Db::open_rw(&cli.db)?;
            let logged = match std::fs::read_to_string(&log) {
                Ok(text) => db.import_log(&pacman::read_log(&text))?,
                Err(_) => 0,
            };
            let first = db.last_sync()?.is_none();
            let r = db.sync(&pkgs, "pacman")?;
            if !quiet {
                println!("{} packages{}", pkgs.len(), if first { " (first sync: taken as a snapshot)" } else { "" });
                if logged > 0 {
                    println!("history: {logged} entries from {}", log.display());
                }
                if r.changed() && !first {
                    let parts = [
                        (r.installed, "installed"),
                        (r.upgraded, "upgraded"),
                        (r.downgraded, "downgraded"),
                        (r.reinstalled, "reinstalled"),
                        (r.removed, "removed"),
                        (r.reason_changed, "reason changed"),
                    ];
                    let s: Vec<String> = parts.iter().filter(|(n, _)| *n > 0).map(|(n, w)| format!("{n} {w}")).collect();
                    println!("{}", s.join(", "));
                }
            }
            Ok(())
        }
        Cmd::List { explicit, deps, orphans, noted, unnoted } => {
            let db = Db::open(&cli.db)?;
            let pkgs = db.packages()?;
            let notes = db.notes()?;
            let g = Graph::new(&pkgs);
            let orphan_set: Vec<&str> = if orphans { g.orphans() } else { vec![] };
            let width = pkgs.iter().map(|p| p.name.len()).max().unwrap_or(0);
            for p in &pkgs {
                let note = notes.get(&p.name);
                let keep = (!explicit || p.explicit)
                    && (!deps || !p.explicit)
                    && (!orphans || orphan_set.contains(&p.name.as_str()))
                    && (!noted || note.is_some())
                    && (!unnoted || note.is_none());
                if keep {
                    match note {
                        Some(n) => println!("{:width$}  {:20}  {n}", p.name, p.version),
                        None => println!("{:width$}  {}", p.name, p.version),
                    }
                }
            }
            Ok(())
        }
        Cmd::Info { package } => {
            let db = Db::open(&cli.db)?;
            let pkgs = db.packages()?;
            let g = Graph::new(&pkgs);
            let Some(p) = db.package(&package)? else { bail!("{package} is not installed") };
            let row = |k: &str, v: &str| {
                if !v.is_empty() {
                    println!("{k:12} {v}");
                }
            };
            row("Name", &p.name);
            row("Version", &p.version);
            row("Description", &p.description);
            row("URL", &p.url);
            row("Repo", &p.repo);
            row("Installed", if p.explicit { "explicitly" } else { "as a dependency" });
            row("Note", &db.note(&p.name)?.unwrap_or_default());
            row("Size", &human(p.size));
            row("Licenses", &p.licenses.join(" "));
            row("Depends on", &p.depends.join(" "));
            row("Provides", &p.provides.join(" "));
            row("Needed by", &g.needed_by(&p.name).join(" "));
            let opt: Vec<String> = g.optional_for(&p.name).iter().map(|(n, _)| n.to_string()).collect();
            row("Optional for", &opt.join(" "));
            row("Conflicts", &p.conflicts.join(" "));
            row("Packager", &p.packager);
            let config: Vec<String> = p.backup.iter().map(|(f, _)| format!("/{f}")).collect();
            row("Config files", &config.join(" "));
            Ok(())
        }
        Cmd::Why { package } => {
            let db = Db::open(&cli.db)?;
            let pkgs = db.packages()?;
            let g = Graph::new(&pkgs);
            let note = db.note(&package)?;
            let Some(p) = g.get(&package) else {
                match note {
                    Some(n) => println!("{package} is not installed. Note: {n}"),
                    None => println!("{package} is not installed"),
                }
                return Ok(());
            };
            if let Some(n) = &note {
                println!("note: {n}");
            }
            let chains = g.why(&package);
            if p.explicit {
                println!("{package} was installed explicitly{}", if note.is_none() { " (no note; add one with `native note`)" } else { "" });
            }
            if !chains.is_empty() {
                println!("{}needed by:", if p.explicit { "also " } else { "" });
                let mut chains = chains;
                chains.sort_by(|a, b| a.len().cmp(&b.len()).then_with(|| a.cmp(b)));
                for c in chains {
                    println!("  {}", c.join(" -> "));
                }
            } else if !p.explicit {
                println!("{package} was installed as a dependency, but nothing needs it now (an orphan)");
            }
            let opt = g.optional_for(&package);
            if !opt.is_empty() {
                println!("optional for:");
                for (n, why) in opt {
                    println!("  {n}{}", if why.is_empty() { String::new() } else { format!(": {why}") });
                }
            }
            Ok(())
        }
        Cmd::Note { package, text, clear } => {
            if clear {
                let mut db = Db::open_rw(&cli.db)?;
                if !db.clear_note(&package)? {
                    println!("{package} had no note");
                }
            } else if text.is_empty() {
                let db = Db::open(&cli.db)?;
                match db.note(&package)? {
                    Some(n) => println!("{n}"),
                    None => println!("{package} has no note"),
                }
            } else {
                let mut db = Db::open_rw(&cli.db)?;
                if db.package(&package)?.is_none() {
                    println!("note: {package} is not installed; the note is kept for when it is");
                }
                db.set_note(&package, &text.join(" "))?;
            }
            Ok(())
        }
        Cmd::Files { package } => {
            let db = Db::open(&cli.db)?;
            let Some(p) = db.package(&package)? else { bail!("{package} is not installed") };
            for f in p.files {
                println!("/{f}");
            }
            Ok(())
        }
        Cmd::Owns { path } => {
            let db = Db::open(&cli.db)?;
            let abs = std::fs::canonicalize(&path).unwrap_or(path.clone());
            let rel = abs.to_string_lossy().trim_start_matches('/').to_string();
            let owners = db.owners(&rel)?;
            if owners.is_empty() {
                bail!("no package owns /{rel}");
            }
            for o in owners {
                println!("/{rel} is owned by {o}");
            }
            Ok(())
        }
        Cmd::History { package, count } => {
            let db = Db::open(&cli.db)?;
            for h in db.history(package.as_deref(), count)? {
                let v = match (&h.old_version, &h.new_version) {
                    (Some(o), Some(n)) if o != n => format!("{o} -> {n}"),
                    (_, Some(n)) => n.clone(),
                    (Some(o), None) => o.clone(),
                    _ => String::new(),
                };
                println!("{}  {:12} {} {v}", h.time, h.action, h.package);
            }
            if let Some(t) = db.last_sync()? {
                println!("(last synced from pacman {t})");
            }
            Ok(())
        }
    }
}

/// Plan with `make_plan`, show the plan, ask, download, and commit.
fn transact(cli: &Cli, args: &TxArgs, make_plan: impl FnOnce(&Config, &[pkginfo::Package]) -> Result<resolve::Plan>) -> Result<()> {
    let cfg = Config::load(&in_root(&cli.root, &cli.config))?;
    if !args.dry_run && !running_as_root() && cli.root == Path::new("/") {
        bail!("changing the system needs root");
    }
    let mut db = if args.dry_run && cli.db.exists() { Db::open(&cli.db)? } else { Db::open_rw(&cli.db)? };
    // Until native does all the installing, pick up whatever pacman did since.
    if cfg.pacman_compat && cli.pacman_db.is_dir() && !args.dry_run {
        db.sync(&pacman::read_local(&cli.pacman_db)?, "pacman")?;
    }
    let installed = if args.dry_run && cfg.pacman_compat && cli.pacman_db.is_dir() { pacman::read_local(&cli.pacman_db)? } else { db.packages()? };
    let plan = make_plan(&cfg, &installed)?;
    if plan.is_empty() {
        println!("nothing to do");
        return Ok(());
    }
    print_plan(&plan);
    if args.dry_run {
        return Ok(());
    }
    if !args.yes && std::io::stdin().is_terminal() {
        eprint!("go ahead? [Y/n] ");
        let mut answer = String::new();
        std::io::stdin().read_line(&mut answer)?;
        if !matches!(answer.trim(), "" | "y" | "Y" | "yes") {
            bail!("stopped; nothing was changed");
        }
    }
    let mut files = std::collections::HashMap::new();
    for i in &plan.install {
        files.insert(i.sp.pkg.name.clone(), fetch::package(&cfg, &cli.root, &i.sp)?);
    }
    let out = tx::commit(&cfg, &cli.root, &mut db, &plan, &files, &tx::Options { run_scripts: true })?;
    for c in &out.kept_configs {
        println!("kept your {c}; the new default is /{}{c}  (native diff shows the change)", tx::DEFAULTS);
    }
    for c in &out.saved_configs {
        println!("your changed config was kept as {c}");
    }
    Ok(())
}

fn print_plan(plan: &resolve::Plan) {
    use resolve::Why;
    for r in &plan.remove {
        println!("  remove   {} {}  ({})", r.name, r.version, r.why);
    }
    for i in &plan.install {
        let p = &i.sp.pkg;
        let (verb, why) = match &i.why {
            Why::Requested => ("install", String::new()),
            Why::Dependency(by) => ("install", format!("  (needed by {by})")),
            Why::Upgrade => ("upgrade", String::new()),
            Why::Rebuild => ("rebuild", "  (same version, new build)".into()),
            Why::Replaces(names) => ("install", format!("  (replaces {})", names.join(", "))),
        };
        match &i.old {
            Some(o) if o != &p.version => println!("  {verb:8} {} {o} -> {}{why}", p.name, p.version),
            _ => println!("  {verb:8} {} {}{why}", p.name, p.version),
        }
    }
    let size: u64 = plan.install.iter().map(|i| i.sp.csize).sum();
    println!("{} to install, {} to remove, {} to download (less what's cached)", plan.install.len(), plan.remove.len(), human(size as i64));
}

fn running_as_root() -> bool {
    use std::os::unix::fs::MetadataExt;
    std::fs::metadata("/proc/self").is_ok_and(|m| m.uid() == 0)
}

fn human(bytes: i64) -> String {
    let b = bytes as f64;
    match bytes {
        b2 if b2 >= 1 << 30 => format!("{:.1} GiB", b / (1u64 << 30) as f64),
        b2 if b2 >= 1 << 20 => format!("{:.1} MiB", b / (1u64 << 20) as f64),
        b2 if b2 >= 1 << 10 => format!("{:.1} KiB", b / 1024.0),
        _ => format!("{bytes} B"),
    }
}
