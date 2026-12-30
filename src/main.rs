mod show;

use native_core::{apps, config, db, fetch, graph, out, err, pkgfile, pkginfo, resolve, running_as_root, syncdb, tx, ui, version};

use anyhow::{Context, Result, bail};
use clap::{CommandFactory, FromArgMatches, Parser, Subcommand};
use db::Db;
use graph::Graph;
use config::{Config, in_root};
use std::collections::BTreeMap;
use std::io::IsTerminal;
use std::path::{Path, PathBuf};

#[derive(Parser)]
#[command(name = "native", version, about = "Package manager: notes, history and one CLI over what buildbot builds", styles = help_styles())]
struct Cli {
    /// The native database
    #[arg(long, env = "NATIVE_DB", default_value = "/var/lib/native/native.db", value_name = "FILE", global = true)]
    db: PathBuf,
    /// Act on the system installed under this directory instead of /
    #[arg(long, default_value = "/", value_name = "DIR", global = true)]
    root: PathBuf,
    /// native's configuration
    #[arg(long, default_value = "/etc/native.toml", value_name = "FILE", global = true)]
    config: PathBuf,
    /// Leave out for the browser (native-tui)
    #[command(subcommand)]
    cmd: Option<Cmd>,
}

#[derive(Subcommand)]
enum Cmd {
    /// Install packages (and what they need) from the repos, or package files from disk
    ///
    /// One no repo has yet is built on the build server first, and installs
    /// itself once it is published; a desktop notification says when. A
    /// project's page (GitHub, GitLab, Codeberg, PyPI, crates.io, npm) gets
    /// a build file written for it by `buildbot new`, which shows it first.
    Install {
        /// Packages, groups (every package in the group), package files, or project pages
        #[arg(required = true)]
        packages: Vec<String>,
        /// Stay until what is being built on the build server is installed
        #[arg(long)]
        wait: bool,
        /// Skip the ones already installed at the version they'd get
        #[arg(long)]
        needed: bool,
        /// Mark them as installed for something else (orphans once nothing needs them)
        #[arg(long, conflicts_with = "asexplicit")]
        asdeps: bool,
        /// Mark them as installed on purpose, even ones already there as dependencies
        #[arg(long)]
        asexplicit: bool,
        #[command(flatten)]
        tx: TxArgs,
    },
    /// Remove packages and the dependencies only they needed
    Remove {
        #[arg(required = true)]
        packages: Vec<String>,
        /// Also remove what depends on them
        #[arg(short, long)]
        cascade: bool,
        /// Delete their config files too, even ones you changed (otherwise kept as .saved)
        #[arg(short, long)]
        purge: bool,
        /// Leave the dependencies only they needed
        #[arg(short, long)]
        keep_deps: bool,
        /// Allow removing packages the system can't run without
        #[arg(long)]
        force: bool,
        #[command(flatten)]
        tx: TxArgs,
    },
    /// Refresh the repos and upgrade everything
    Update {
        /// Use the repo databases already downloaded
        #[arg(long)]
        no_refresh: bool,
        /// Leave these as they are this time (`hold` keeps them for good)
        #[arg(long, value_delimiter = ',', value_name = "PKG")]
        ignore: Vec<String>,
        /// Also go back to a repo's older version (forge rolled it back)
        #[arg(long)]
        downgrade: bool,
        #[command(flatten)]
        tx: TxArgs,
    },
    /// Search the repos by name and description
    Search {
        /// Words that must all appear; none lists everything
        terms: Vec<String>,
        /// Names only
        #[arg(short, long)]
        quiet: bool,
        /// One line per package (for fzf and other pickers)
        #[arg(short, long)]
        lines: bool,
        /// Search what's installed instead of the repos
        #[arg(short, long)]
        installed: bool,
        /// `name<TAB>description`, for shell completions
        #[arg(long, hide = true)]
        tab: bool,
    },
    /// What a package is, its note, and who needs it
    Info { package: String },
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
        /// Only packages no repo has (nothing will update them)
        #[arg(long)]
        foreign: bool,
        /// What `update` would change, as `name old new` (from the latest refresh, no root needed)
        #[arg(short, long)]
        upgradable: bool,
        /// As name, version, arch: what a build records in the package it makes
        #[arg(long, hide = true)]
        buildinfo: bool,
    },
    /// Why a package is installed: your note and what pulled it in
    Why { package: String },
    /// Show, set or clear the note on a package
    Note {
        package: String,
        /// The note; leave out to show the current one
        text: Vec<String>,
        /// Remove the note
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
    /// Reverse the last transaction, using the cached package files
    Undo {
        #[command(flatten)]
        tx: TxArgs,
    },
    /// Go back to an older cached version of a package, and hold it there
    Downgrade {
        package: String,
        /// The version; leave out for the newest older one
        version: Option<String>,
        #[command(flatten)]
        tx: TxArgs,
    },
    /// Keep a package at its version through updates (no package: list the holds)
    Hold {
        package: Option<String>,
        /// Why, for later
        reason: Vec<String>,
    },
    /// Let a held package update again
    Unhold { package: String },
    /// What you asked the build server for that isn't published yet, and where each stands
    Waiting {
        /// Install each as it is published, in the background (started by `native install`)
        #[arg(long, hide = true)]
        watch: bool,
    },
    /// Call off a package's build on the build server, and stop waiting for it
    ///
    /// Its queued build is taken out and a build of it that is running ends;
    /// the server's other builds go on. One that was only asked for, by
    /// `native install`, leaves the server's tree at its next cycle.
    Cancel {
        #[arg(required = true)]
        packages: Vec<String>,
    },
    /// Have the build server build a package before everything else waiting
    First { package: String },
    /// Your config files against the packages' defaults; with a path, the diff
    Diff { path: Option<PathBuf> },
    /// Check installed files: missing ones; with --full, changed content, permissions and links too
    Check {
        /// Packages to check; none checks everything
        packages: Vec<String>,
        /// Compare against the package files in the cache (others are only checked for missing files)
        #[arg(long)]
        full: bool,
    },
    /// Remove cached package files, keeping installed versions and a few older ones
    Clean {
        /// Older versions to keep for each package besides the installed one
        /// (default: cache_keep in native.toml)
        #[arg(long)]
        keep: Option<usize>,
        /// Show what would be removed without removing it
        #[arg(short = 'n', long)]
        dry_run: bool,
    },
    /// Check the repos for what's new without installing anything
    Refresh {
        /// Say nothing unless something's wrong
        #[arg(short, long)]
        quiet: bool,
    },
    /// Change why packages are installed: --dep (removable once nothing needs them) or --explicit
    Mark {
        #[arg(required = true)]
        packages: Vec<String>,
        /// Installed as a dependency: removable once nothing needs it
        #[arg(long, conflicts_with = "explicit", required_unless_present = "explicit")]
        dep: bool,
        /// Installed on purpose: stays until you remove it
        #[arg(long)]
        explicit: bool,
    },
    /// Install packages sandboxed, each in its own root (one already installed moves there)
    Sandbox {
        packages: Vec<String>,
        #[command(flatten)]
        tx: TxArgs,
    },
    /// Put sandboxed packages back on the system (their data in ~/.var/app stays)
    Unsandbox {
        #[arg(value_name = "NAME")]
        apps: Vec<String>,
        /// Delete them instead: nothing goes onto the system
        #[arg(long)]
        delete: bool,
        #[command(flatten)]
        tx: TxArgs,
    },
    /// Start a sandboxed package; arguments go to it
    Run {
        #[arg(value_name = "NAME")]
        app: String,
        /// The arguments are the whole command (a program in its root and its arguments)
        #[arg(long)]
        exec: bool,
        #[arg(trailing_var_arg = true, allow_hyphen_values = true)]
        args: Vec<String>,
    },
    /// List what's sandboxed: version, size, and the size it shares with nothing else
    #[command(name = "sandboxed", alias = "apps")]
    Apps {
        /// Every package in a sandbox's root, one per line
        #[arg(long)]
        packages: bool,
    },
    /// Give a sandboxed package a permission: `native allow zoom camera`, `native allow zoom files ~/Documents`
    Allow {
        #[arg(value_name = "NAME")]
        app: String,
        /// wayland, audio, gpu, network, camera; or, with a value: files, devices, persistent,
        /// dbus, dbus_own, system_dbus
        permission: String,
        value: Option<String>,
    },
    /// Take a permission back from a sandboxed package (`native deny zoom network`)
    Deny {
        #[arg(value_name = "NAME")]
        app: String,
        permission: String,
        value: Option<String>,
    },
    /// Put a sandboxed package's permissions back to native's defaults (forgets your changes)
    Reset {
        #[arg(value_name = "NAME")]
        app: String,
    },
    /// Print the dependencies (like `foo>=1.2` or `libfoo.so`) nothing installed satisfies;
    /// a build asks this
    #[command(hide = true)]
    Missing { deps: Vec<String> },
    /// Print the manual page (native.1)
    #[command(hide = true)]
    Man,
    /// Print the fish completions (native.fish)
    #[command(hide = true)]
    Completions,
}

/// What clap can't know: the names the commands take.
const FISH_NAMES: &str = r#"
function __native_takes
    set -l cmd (commandline -opc)
    contains -- $argv[1] $cmd[2..]
end
set -l installed remove info why note files hold unhold check downgrade mark
set -l in_repos install sandbox first cancel
set -l apps run unsandbox allow deny reset
for c in $installed
    complete -c native -n "__native_takes $c" -f -a '(native search --tab -i 2>/dev/null)'
end
for c in $in_repos
    complete -c native -n "__native_takes $c" -f -a '(native search --tab 2>/dev/null)'
end
for c in $apps
    complete -c native -n "__native_takes $c" -f -a '(native sandboxed 2>/dev/null | string replace -r "^(\S+)\s+(\S+)\s+(\S+).*" "\$1\tsandboxed \$2 · \$3")'
end
"#;

/// The repo name for package files installed from disk.
const LOCAL: &str = "local";
/// Search hits from the official tree that no repo has.
const TREE: &str = "tree";

#[derive(clap::Args)]
struct TxArgs {
    /// Show the plan and stop
    #[arg(short = 'n', long)]
    dry_run: bool,
    /// Don't ask before going ahead
    #[arg(short, long)]
    yes: bool,
    /// Download what the plan needs and stop
    #[arg(short = 'w', long)]
    download_only: bool,
    /// Skip dependency version checks; twice skips dependency checks entirely
    #[arg(short = 'd', long, action = clap::ArgAction::Count)]
    nodeps: u8,
    /// Treat a package as installed for dependency checks (name or name=version)
    #[arg(long, value_name = "PKG")]
    assume_installed: Vec<String>,
    /// Write over these paths (globs) even if they exist or another package owns them
    #[arg(long, value_name = "GLOB")]
    overwrite: Vec<String>,
    /// Change only the database: no files written or removed, no install scripts
    #[arg(long)]
    dbonly: bool,
    /// Don't run install scripts (hooks still run)
    #[arg(long)]
    noscriptlet: bool,
}

/// `native:` in red on a terminal, for errors.
fn error_mark() -> String {
    use std::io::IsTerminal;
    if std::env::var_os("NO_COLOR").is_none() && std::io::stderr().is_terminal() {
        format!("\x1b[1;38;2;{};{};{}mnative:\x1b[0m", ui::RED.0, ui::RED.1, ui::RED.2)
    } else {
        "native:".to_string()
    }
}

fn main() {
    // `native list | head` ends quietly; a commit holds SIGPIPE itself.
    // SAFETY: restoring the default disposition.
    unsafe { libc::signal(libc::SIGPIPE, libc::SIG_DFL) };
    // Files and directories native creates aren't shaped by the caller's umask.
    // SAFETY: umask has no failure mode.
    unsafe { libc::umask(0o022) };
    let mut cmd = Cli::command();
    let template = help_template(&cmd);
    cmd = cmd.help_template(template);
    let cli = Cli::from_arg_matches(&cmd.get_matches()).unwrap_or_else(|e| e.exit());
    if let Err(e) = run(cli) {
        native_core::log::write("NATIVE", &format!("error: {e:#}"));
        eprintln!("{} {e:#}", error_mark());
        std::process::exit(1);
    }
}

/// The commands `--help` lists, in sections.
const HELP_SECTIONS: &[(&str, &[&str])] = &[
    ("Packages", &["install", "remove", "update", "search", "info", "list"]),
    ("Looking into them", &["why", "note", "files", "owns", "history", "check", "diff"]),
    ("Going back", &["undo", "downgrade", "hold", "unhold"]),
    ("Sandboxed", &["sandbox", "unsandbox", "run", "sandboxed", "allow", "deny", "reset"]),
    ("Upkeep", &["refresh", "clean", "mark"]),
];

/// `native --help` with the commands in sections; any a section misses goes last.
fn help_template(cmd: &clap::Command) -> String {
    let w = cmd.get_subcommands().filter(|s| !s.is_hide_set()).map(|s| s.get_name().len()).max().unwrap_or(0);
    let line = |s: &clap::Command| format!("  {}  {}\n", ui::pad(&ui::cb(ui::FROST, s.get_name()), w), s.get_about().map(|a| a.to_string()).unwrap_or_default());
    let mut text = String::new();
    for (title, names) in HELP_SECTIONS {
        text += &format!("{}\n", ui::b(format!("{title}:")));
        for s in names.iter().filter_map(|n| cmd.find_subcommand(n)) {
            text += &line(s);
        }
        text += "\n";
    }
    let rest: Vec<&clap::Command> = cmd.get_subcommands().filter(|s| !s.is_hide_set() && !HELP_SECTIONS.iter().any(|(_, n)| n.contains(&s.get_name()))).collect();
    if !rest.is_empty() {
        text += &format!("{}\n", ui::b("Other:"));
        for s in rest {
            text += &line(s);
        }
        text += "\n";
    }
    format!("{{about-with-newline}}\n{{usage-heading}} {{usage}}\n\n{text}{}\n{{options}}{{after-help}}", ui::b("Options:"))
}

/// `--help` in the colors the rest of native uses.
fn help_styles() -> clap::builder::Styles {
    use clap::builder::styling::{Color, RgbColor, Style};
    let fg = |(r, g, b): ui::Rgb| Style::new().fg_color(Some(Color::Rgb(RgbColor(r, g, b))));
    clap::builder::Styles::styled()
        .header(Style::new().bold())
        .usage(Style::new().bold())
        .literal(fg(ui::FROST).bold())
        .placeholder(fg(ui::DIM))
        .valid(fg(ui::GREEN))
        .invalid(fg(ui::YELLOW))
        .error(fg(ui::RED).bold())
}

/// The manual page, written from the same definitions `--help` prints.
fn man() -> String {
    use clap::{Args, CommandFactory};
    fn esc(s: &str) -> String {
        s.replace('\\', "\\e").replace('-', "\\-").replace('`', "")
    }
    fn usage(a: &clap::Arg) -> String {
        let value = a.get_value_names().map(|v| v.join(" ")).unwrap_or_default();
        if a.is_positional() {
            let many = a.get_num_args().is_some_and(|n| n.max_values() > 1);
            let v = format!("\\fI{}\\fR{}", esc(&value.to_lowercase()), if many { "..." } else { "" });
            return if a.is_required_set() { v } else { format!("[{v}]") };
        }
        let mut names = vec![];
        if let Some(c) = a.get_short() {
            names.push(format!("\\fB\\-{c}\\fR"));
        }
        if let Some(l) = a.get_long() {
            names.push(format!("\\fB\\-\\-{}\\fR", esc(l)));
        }
        let takes = a.get_action().takes_values();
        format!("{}{}", names.join(", "), if takes { format!(" \\fI{}\\fR", esc(&value.to_lowercase())) } else { String::new() })
    }
    fn help(a: &clap::Arg) -> String {
        let mut h = a.get_help().map(|h| h.to_string()).unwrap_or_default();
        if let Some(d) = a.get_default_values().first().filter(|_| a.get_action().takes_values()) {
            h.push_str(&format!(" (default: {})", d.to_string_lossy()));
        }
        esc(&h)
    }
    fn options<'a>(out: &mut String, args: impl Iterator<Item = &'a clap::Arg>, indent: bool) {
        for a in args.filter(|a| !a.is_positional() && !a.is_hide_set()) {
            if indent {
                out.push_str(".RS\n");
            }
            out.push_str(&format!(".TP\n{}\n{}\n", usage(a), help(a)));
            if indent {
                out.push_str(".RE\n");
            }
        }
    }
    let cmd = Cli::command();
    let shared: Vec<String> = TxArgs::augment_args(clap::Command::new("tx")).get_arguments().map(|a| a.get_id().to_string()).collect();
    let mut out = format!(".TH NATIVE 1 \"\" \"native {}\"\n", env!("CARGO_PKG_VERSION"));
    out.push_str(".SH NAME\nnative \\- package manager: install, remove, update, undo, and apps in sandboxes\n");
    out.push_str(".SH SYNOPSIS\n\\fBnative\\fR [\\fIoptions\\fR] \\fIcommand\\fR [\\fIarguments\\fR]\n.br\n\\fBnative\\fR\n");
    out.push_str(".SH DESCRIPTION\nnative installs packages from its repos, keeps a note and a history for each, and can reverse what it did.\nWithout a command it opens the browser (native\\-tui).\nCommands that change the system need root.\n");
    out.push_str(".SH COMMANDS\n");
    for sub in cmd.get_subcommands().filter(|c| !c.is_hide_set()) {
        let mut line = format!("\\fBnative {}\\fR", esc(sub.get_name()));
        if sub.get_arguments().any(|a| !a.is_positional() && !a.is_hide_set()) {
            line.push_str(" [\\fIoptions\\fR]");
        }
        for a in sub.get_arguments().filter(|a| a.is_positional()) {
            line.push_str(&format!(" {}", usage(a)));
        }
        out.push_str(&format!(".TP\n{line}\n{}\n", esc(&sub.get_about().map(|a| a.to_string()).unwrap_or_default())));
        options(&mut out, sub.get_arguments().filter(|a| !shared.contains(&a.get_id().to_string())), true);
        if sub.get_arguments().any(|a| shared.contains(&a.get_id().to_string())) {
            out.push_str(".RS\n.PP\nAlso takes the transaction options below.\n.RE\n");
        }
    }
    out.push_str(".SH TRANSACTION OPTIONS\nFor the commands that install or remove packages.\n");
    options(&mut out, TxArgs::augment_args(clap::Command::new("tx")).get_arguments(), false);
    out.push_str(".SH OPTIONS\n");
    options(&mut out, cmd.get_arguments(), false);
    out.push_str(".SH FILES\n");
    for (f, what) in [
        ("/etc/native.toml", "Configuration: the repos, and packages to hold or protect."),
        ("/etc/native/hooks", "Your own hooks, run with the ones packages install."),
        ("/etc/native/apps", "Permissions you changed for sandboxed apps."),
        ("/var/lib/native/native.db", "The database: installed packages, notes and history."),
        ("/var/lib/native/apps", "The sandboxed apps, each in its own root."),
        ("/usr/share/defaults", "Each package's config files as packaged; \\fBnative diff\\fR compares yours against them."),
        ("/var/log/native.log", "What every transaction did."),
    ] {
        out.push_str(&format!(".TP\n\\fI{f}\\fR\n{what}\n"));
    }
    out.push_str(".SH EXAMPLES\n.nf\nsudo native install firefox\nsudo native update\nnative why readline\nsudo native undo\nsudo native sandbox zoom\nsudo native allow zoom files ~/Documents\nnative run zoom\n.fi\n");
    out
}

/// No command: hand over to the browser, a separate program so the one
/// that changes the system stays small. The same options go along.
fn browser() -> Result<()> {
    use std::os::unix::process::CommandExt;
    let here = std::env::current_exe().ok().and_then(|e| e.parent().map(|d| d.join("native-tui"))).filter(|p| p.exists());
    let e = std::process::Command::new(here.unwrap_or_else(|| "native-tui".into())).args(std::env::args_os().skip(1)).exec();
    if e.kind() == std::io::ErrorKind::NotFound {
        bail!("the browser is native-tui, which isn't installed; `native --help` lists the commands");
    }
    Err(e.into())
}

fn run(mut cli: Cli) -> Result<()> {
    cli.db = in_root(&cli.root, &cli.db);
    let Some(cmd) = cli.cmd.take() else { return browser() };
    match cmd {
        Cmd::Man => {
            print!("{}", man());
            Ok(())
        }
        Cmd::Completions => {
            clap_complete::generate(clap_complete::Shell::Fish, &mut Cli::command(), "native", &mut std::io::stdout());
            print!("{FISH_NAMES}");
            Ok(())
        }
        Cmd::Install { ref packages, needed, asdeps, asexplicit, wait, ref tx } => {
            let mut built = vec![];
            transact(&cli, tx, false, |cfg, _db, installed| {
            // Package files given on the command line come first, so they win over
            // the repo's version; their dependencies come from the repos.
            let mut repo = vec![];
            let mut names = vec![];
            // repo/name: that repo's package, not the first repo's.
            let mut from: Vec<(String, String)> = vec![];
            // Project pages: buildbot new writes a build file, shows it and adds it.
            let mut new = vec![];
            for t in packages.iter().filter(|t| t.starts_with("https://") || t.starts_with("http://")) {
                let name = project_name(t).with_context(|| format!("no package name in {t}: `buildbot new <name> {t}` names it"))?;
                if tx.dry_run || cli.root != Path::new("/") {
                    bail!("{t}: a project page is only added for real, on this system");
                }
                err!("{} {name}: writing its build file from {t}", ui::cb(ui::FROST, "::"));
                let mut c = as_user("buildbot");
                c.args(["new", &name, t]);
                if tx.yes || !std::io::stdin().is_terminal() {
                    c.arg("--yes");
                }
                if !c.status().is_ok_and(|s| s.success()) {
                    bail!("{name} wasn't added to the build server's tree");
                }
                new.push(name);
            }
            for t in packages.iter().filter(|t| !t.starts_with("https://") && !t.starts_with("http://")) {
                let path = Path::new(t);
                if let Some((r, n)) = t.split_once('/').filter(|(r, n)| !r.is_empty() && !n.contains('/') && !path.exists()) {
                    from.push((r.to_string(), n.to_string()));
                    names.push(n.to_string());
                } else if t.contains(".native.tar") && path.is_file() {
                    let path = std::fs::canonicalize(path)?;
                    let mut pf = pkgfile::PkgFile::read(&path)?;
                    cfg.adapt(&mut pf.info);
                    names.push(pf.info.name.clone());
                    let csize = path.metadata()?.len();
                    repo.push(syncdb::SyncPkg { repo: LOCAL.into(), filename: path.to_string_lossy().into(), csize, sha256: String::new(), pkg: pf.info });
                } else {
                    names.push(t.clone());
                }
            }
            match fetch::cached(cfg, &cli.root).or_else(|_| fetch::refresh(cfg, &cli.root)) {
                Ok(r) => repo.extend(r),
                Err(e) if names.len() > repo.len() => return Err(e),
                Err(_) => {}
            }
            for (r, n) in &from {
                if !repo.iter().any(|sp| &sp.repo == r && &sp.pkg.name == n) {
                    bail!("{r} has no {n}");
                }
                repo.retain(|sp| &sp.pkg.name != n || &sp.repo == r);
            }
            // A name nothing published has, but the build server's tree does:
            // asked for there, and installed now if that built it, else by
            // the update that finds it published.
            let mut notes = vec![];
            let has = |repo: &[syncdb::SyncPkg], n: &str| repo.iter().any(|sp| sp.pkg.name == n || sp.pkg.groups.iter().any(|g| g == n) || sp.pkg.provides.iter().any(|p| pkginfo::dep_name(p) == n));
            if !tx.dry_run && cli.root == Path::new("/") {
                let tree = native_core::tree::read(cfg, &cli.root);
                let mut asked: Vec<String> = names.iter().filter(|n| !has(&repo, n) && ask_buildbot(n, &tree, tx.yes)).cloned().collect();
                for n in &new {
                    let kept = as_user("buildbot").args(["set", n, "keep", "on"]).stdin(std::process::Stdio::null()).stdout(std::process::Stdio::null()).status().is_ok_and(|s| s.success());
                    let _ = as_user("buildbot").args(["--detach", "build", n]).stdin(std::process::Stdio::null()).status();
                    if kept {
                        asked.push(n.clone());
                    }
                }
                names.extend(new.iter().cloned());
                if !asked.is_empty() {
                    let fresh = fetch::refresh(cfg, &cli.root)?;
                    repo.retain(|sp| sp.repo == LOCAL);
                    repo.extend(fresh);
                    let later: Vec<String> = asked.into_iter().filter(|n| !has(&repo, n)).collect();
                    if !later.is_empty() {
                        native_core::waiting::add(&cli.root, &later)?;
                        start_watch();
                        let one = later.len() == 1;
                        notes.push(format!("{} {} built on the build server, and {} once published (`native waiting` shows where {} stand{})", later.join(", "), if one { "is being" } else { "are being" }, if one { "installs itself" } else { "install themselves" }, if one { "it" } else { "they" }, if one { "s" } else { "" }));
                        names.retain(|n| !later.contains(n));
                        built = later;
                    }
                }
            }
            // A name no package has or provides, but a group does: the group's packages.
            let mut wanted = vec![];
            for n in names {
                let known = repo.iter().any(|sp| sp.pkg.name == n || sp.pkg.provides.iter().any(|p| pkginfo::dep_name(p) == n));
                let mut members: Vec<String> = if known { vec![] } else { repo.iter().filter(|sp| sp.pkg.groups.contains(&n)).map(|sp| sp.pkg.name.clone()).collect() };
                members.sort();
                members.dedup();
                if members.is_empty() {
                    wanted.push(n);
                } else {
                    notes.push(format!("group {n}: {}", members.join(" ")));
                    wanted.extend(members);
                }
            }
            let mut plan = resolve::install(installed, &repo, &wanted)?;
            if needed {
                let before = plan.install.len();
                plan.install.retain(|i| !(wanted.contains(&i.sp.pkg.name) && i.old.as_deref() == Some(i.sp.pkg.version.as_str())));
                if plan.install.len() < before {
                    notes.push(format!("{} already up to date, skipped", before - plan.install.len()));
                }
            }
            if asdeps || asexplicit {
                for i in plan.install.iter_mut().filter(|i| wanted.contains(&i.sp.pkg.name)) {
                    i.explicit = asexplicit;
                }
            }
            plan.notes.splice(0..0, notes);
            Ok(plan)
        })?;
            if wait && !built.is_empty() {
                wait_for(&cli, &built);
            }
            Ok(())
        }
        Cmd::Remove { ref packages, cascade, purge, keep_deps, force, ref tx } => {
            let how = resolve::RemoveHow { cascade, purge, keep_deps, nodeps: tx.nodeps > 0, force };
            transact(&cli, tx, false, |cfg, _db, installed| resolve::remove(installed, packages, how, &cfg.protect)).map(drop)
        }
        Cmd::Update { no_refresh, ref ignore, downgrade, ref tx } => transact(&cli, tx, true, |cfg, db, installed| {
            let repo = if no_refresh {
                fetch::cached(cfg, &cli.root)?
            } else if tx.dry_run && !running_as_root() {
                // Refreshing writes root's cache; a look without root uses the last refresh.
                err!("(not root: using the repo databases from the last refresh)");
                fetch::cached(cfg, &cli.root)?
            } else {
                let repo = refresh_shown(cfg, &cli.root, false)?;
                out!("");
                repo
            };
            // A package with no repo on record came from the repo with that
            // very version.
            let mut first = std::collections::HashMap::new();
            for sp in &repo {
                first.entry(sp.pkg.name.as_str()).or_insert(sp);
            }
            for p in installed.iter().filter(|p| p.repo.is_empty()) {
                if let Some(sp) = first.get(p.name.as_str()).filter(|sp| sp.pkg.version == p.version) {
                    let _ = db.set_repo(&p.name, &sp.repo);
                }
            }
            // One from a repo that goes by another name now is on record
            // under the name of the repo that has that very version.
            for p in installed.iter().filter(|p| !p.repo.is_empty() && p.repo != LOCAL && !cfg.repos.iter().any(|r| r.name == p.repo)) {
                if let Some(sp) = first.get(p.name.as_str()).filter(|sp| sp.pkg.version == p.version) {
                    let _ = db.move_repo(&p.name, &sp.repo);
                }
            }
            // One line naming what no repo has, so nothing updates.
            let foreign: Vec<&str> = installed.iter().filter(|p| !first.contains_key(p.name.as_str())).map(|p| p.name.as_str()).collect();
            let foreign = (!foreign.is_empty()).then(|| format!("{} {}", ui::d("not in any repo, so nothing updates them:"), foreign.iter().map(|n| ui::b(n)).collect::<Vec<_>>().join(&ui::d(", "))));
            let mut hold = cfg.hold.clone();
            hold.extend(db.holds()?.into_keys());
            hold.extend(ignore.iter().cloned());
            let mut plan = resolve::update_with(installed, &repo, &hold, downgrade)?;
            // What was asked for before it was published: installed once it is.
            let waiting = native_core::waiting::list(&cli.root);
            let ready: Vec<String> = waiting.iter().filter(|n| first.contains_key(n.as_str()) && !installed.iter().any(|p| &p.name == *n)).cloned().collect();
            if !ready.is_empty() {
                let more = resolve::install(installed, &repo, &ready)?;
                for i in more.install {
                    if !plan.install.iter().any(|j| j.sp.pkg.name == i.sp.pkg.name) {
                        plan.install.push(i);
                    }
                }
                plan.remove.extend(more.remove);
            }
            let still: Vec<String> = waiting.iter().filter(|n| !first.contains_key(n.as_str())).cloned().collect();
            let mut gone = vec![];
            if !still.is_empty() {
                match waiting_report(&still) {
                    Some(report) => {
                        for (name, line, let_go, _) in report {
                            plan.notes.push(format!("{} {}", ui::b(&name), ui::d(&line)));
                            if let_go {
                                gone.push(name);
                            }
                        }
                    }
                    None => plan.notes.push(format!("{} {}", ui::d("still being built on the build server:"), still.join(", "))),
                }
            }
            if !tx.dry_run {
                native_core::waiting::forget(&cli.root, |n| installed.iter().any(|p| p.name == n) || gone.iter().any(|g| g == n))?;
            }
            plan.notes.extend(foreign);
            Ok(plan)
        })
        .and_then(|_| update_apps(&cli, tx)),
        Cmd::Sandbox { ref packages, ref tx } => sandbox(&cli, packages, tx),
        Cmd::Unsandbox { ref apps, delete, ref tx } => unsandbox(&cli, apps, delete, tx),
        Cmd::Run { ref app, exec, ref args } => {
            let a = apps::load(app)?;
            let code = if exec { apps::run(&a, &apps::global()?, Some(args), &[])? } else { apps::run(&a, &apps::global()?, None, args)? };
            std::process::exit(code);
        }
        Cmd::Apps { packages } => {
            for name in apps::list() {
                let db = Db::open(&apps::db_path(&name))?;
                let pkgs = db.packages()?;
                if packages {
                    for p in &pkgs {
                        println!("{}", p.name);
                    }
                    continue;
                }
                let a = apps::load(&name)?;
                let version = pkgs.iter().find(|p| p.name == a.package).map(|p| p.version.clone()).unwrap_or_else(|| "?".into());
                let (total, own) = apps::size(&name);
                println!(
                    "{} {} {} {}  {} {}  {}",
                    ui::cb(ui::FROST, format!("{name:<16}")),
                    ui::c(ui::GREEN, format!("{version:<22}")),
                    ui::d(format!("{:<28}", a.id)),
                    ui::b(format!("{:>10}", human(total as i64))),
                    format!("{:>10}", human(own as i64)),
                    ui::d("its own"),
                    ui::d(format!("{} packages", pkgs.len()))
                );
            }
            Ok(())
        }
        Cmd::Allow { ref app, ref permission, ref value } | Cmd::Deny { ref app, ref permission, ref value } => {
            let on = matches!(cmd, Cmd::Allow { .. });
            if !running_as_root() {
                bail!("changing an app's permissions needs root (they're in {})", apps::SETTINGS);
            }
            let mut a = apps::load(app)?;
            apps::set(&mut a, permission, value.as_deref(), on)?;
            apps::save(&a)?;
            ui::ok(format!("{app}: {} {permission}{}", if on { "allowed" } else { "denied" }, value.as_deref().map(|v| format!(" {v}")).unwrap_or_default()));
            Ok(())
        }
        Cmd::Reset { ref app } => {
            if !running_as_root() {
                bail!("changing an app's permissions needs root (they're in {})", apps::SETTINGS);
            }
            let path = Path::new(apps::SETTINGS).join(format!("{app}.toml"));
            if !path.exists() {
                ui::ok(format!("{app} already has the defaults"));
                return Ok(());
            }
            if !apps::known_default(app) {
                bail!("native has no defaults for {app}: its settings are all in {}", path.display());
            }
            std::fs::remove_file(&path)?;
            ui::ok(format!("{app}: back to the defaults"));
            Ok(())
        }
        Cmd::Undo { ref tx } => {
            let mut to_hold = vec![];
            let mut back = (vec![], 0);
            let done = transact(&cli, tx, false, |cfg, db, installed| {
                if let Some(t) = db.last_tx()? {
                    back = (t.changes.iter().filter(|c| c.0 == "removed").map(|c| c.1.clone()).collect(), t.started);
                }
                let (plan, hold) = undo_plan(cfg, &cli.root, db, installed)?;
                to_hold = hold;
                Ok(plan)
            })?;
            if done {
                let cfg = Config::load_in(&cli.root, &cli.config)?;
                for f in tx::restore_saved(&cfg, &cli.root, &Db::open(&cli.db)?, &back.0, back.1)? {
                    ui::ok(format!("{f}: your changed copy is back in place"));
                }
                hold_after(&cli, &to_hold, "put back by undo")?;
            }
            Ok(())
        }
        Cmd::Downgrade { ref package, ref version, ref tx } => {
            let done = transact(&cli, tx, false, |cfg, _db, installed| {
                let Some(cur) = installed.iter().find(|p| &p.name == package) else { bail!("{package} is not installed") };
                // Older versions: the cache's, then the ones forge keeps on its server.
                let older_than = |v: &str| version::vercmp(v, &cur.version).is_lt();
                let cached: Vec<fetch::Cached> =
                    fetch::cache_index(cfg, &cli.root).into_iter().filter(|c| &c.name == package && older_than(&c.version)).collect();
                let remote: Vec<fetch::Remote> =
                    fetch::remote_index(cfg).into_iter().filter(|r| &r.name == package && older_than(&r.version)).collect();
                let mut versions: Vec<&str> = cached.iter().map(|c| c.version.as_str()).chain(remote.iter().map(|r| r.version.as_str())).collect();
                versions.sort_by(|a, b| version::vercmp(b, a));
                versions.dedup();
                let pick = match version {
                    Some(v) => versions.iter().find(|x| **x == v.as_str()),
                    None => versions.first(),
                };
                let Some(pick) = pick else {
                    bail!(
                        "no {package} {} in the cache or on the build server; older versions there: {}",
                        version.as_deref().unwrap_or("older than the installed one"),
                        if versions.is_empty() { "none".into() } else { versions.join(", ") }
                    );
                };
                let path = match cached.iter().find(|c| c.version == *pick) {
                    Some(c) => c.path.clone(),
                    None => fetch::fetch_remote(cfg, &cli.root, remote.iter().find(|r| r.version == *pick).expect("listed above"))?,
                };
                let repo = fetch::cached(cfg, &cli.root).unwrap_or_default();
                resolve::revert(installed, &repo, vec![(local_sp(cfg, &path)?, cur.explicit)], &[])
            })?;
            if done {
                hold_after(&cli, std::slice::from_ref(package), "downgraded")?;
            }
            Ok(())
        }
        Cmd::Diff { ref path } => diff(&cli, path.as_deref()),
        Cmd::Search { ref terms, quiet, lines, installed: true, tab } => {
            let db = Db::open(&cli.db)?;
            let pkgs = db.packages()?;
            let notes = db.notes()?;
            let terms: Vec<String> = terms.iter().map(|t| t.to_lowercase()).collect();
            let hit = |p: &pkginfo::Package| {
                let hay = format!("{} {} {}", p.name, p.description, notes.get(&p.name).map(String::as_str).unwrap_or("")).to_lowercase();
                terms.iter().all(|t| hay.contains(t.as_str()))
            };
            if tab {
                for p in pkgs.iter().filter(|p| hit(p)) {
                    println!("{}\t{}", p.name, p.description);
                }
            } else if quiet || lines {
                for p in pkgs.iter().filter(|p| hit(p)) {
                    println!("{}", p.name);
                }
            } else {
                show::list(&pkgs, &notes, hit);
            }
            Ok(())
        }
        Cmd::Search { ref terms, quiet, lines, installed: false, tab } => {
            let cfg = Config::load_in(&cli.root, &cli.config)?;
            let repo = fetch::cached(&cfg, &cli.root).or_else(|_| fetch::refresh(&cfg, &cli.root))?;
            let installed: std::collections::HashMap<String, String> = match Db::open(&cli.db) {
                Ok(db) => db.packages()?.into_iter().map(|p| (p.name, p.version)).collect(),
                Err(_) => Default::default(),
            };
            let terms: Vec<String> = terms.iter().map(|t| t.to_lowercase()).collect();
            // Each name once, from the repo it would install from.
            let mut seen = std::collections::HashSet::new();
            // And what the official tree has that no repo does: the build server can build it.
            let tree = native_core::tree::read(&cfg, &cli.root);
            let published: std::collections::HashSet<&str> = repo.iter().map(|sp| sp.pkg.name.as_str()).collect();
            let unbuilt: Vec<syncdb::SyncPkg> = tree
                .iter()
                .filter(|t| !published.contains(t.name.as_str()) && !t.makes.iter().any(|m| published.contains(m.as_str())))
                .filter(|t| terms.iter().all(|w| search_match(&t.name, &t.description, w)))
                .map(|t| syncdb::SyncPkg {
                    repo: TREE.into(),
                    pkg: pkginfo::Package { name: t.name.clone(), version: t.version.clone(), description: t.description.clone(), ..Default::default() },
                    filename: String::new(),
                    csize: 0,
                    sha256: String::new(),
                })
                .collect();
            let remarks: std::collections::HashMap<String, String> = tree.iter().map(|t| (t.name.clone(), t.remark())).collect();
            let mut hits: Vec<&syncdb::SyncPkg> = repo
                .iter()
                .filter(|sp| seen.insert(sp.pkg.name.as_str()))
                .filter(|sp| terms.iter().all(|t| search_match(&sp.pkg.name, &sp.pkg.description, t)))
                .chain(unbuilt.iter())
                .collect();
            // Name matches first, then alphabetical.
            hits.sort_by_key(|sp| (!terms.iter().any(|t| sp.pkg.name.contains(t.as_str())), sp.pkg.name.clone()));
            if tab {
                for sp in hits {
                    println!("{}\t{}", sp.pkg.name, sp.pkg.description);
                }
            } else if quiet {
                for sp in hits {
                    println!("{}", sp.pkg.name);
                }
            } else if lines {
                show::search_lines(&hits, &installed);
            } else {
                show::search(&hits, &installed, &remarks);
            }
            Ok(())
        }
        Cmd::Waiting { watch: true } => watch(&cli),
        Cmd::Waiting { watch: false } => {
            // Installed by an update that hasn't tidied the list since.
            let installed: Vec<String> = Db::open(&cli.db).and_then(|db| db.packages()).map(|ps| ps.into_iter().map(|p| p.name).collect()).unwrap_or_default();
            let names: Vec<String> = native_core::waiting::list(&cli.root).into_iter().filter(|n| !installed.contains(n)).collect();
            if names.is_empty() {
                println!("{}", ui::d("nothing waiting: everything asked for is published"));
                return Ok(());
            }
            match waiting_report(&names) {
                Some(report) => {
                    let w = report.iter().map(|(n, ..)| n.len()).max().unwrap_or(0);
                    for (name, line, let_go, _) in report {
                        println!("{}  {}{}", ui::b(format!("{name:<w$}")), line, if let_go { ui::d(" (the next `native update` stops waiting for it)") } else { String::new() });
                    }
                }
                None => {
                    for n in &names {
                        println!("{}  {}", ui::b(n), ui::d("(the build server couldn't be asked)"));
                    }
                }
            }
            Ok(())
        }
        Cmd::Cancel { ref packages } => {
            let waited: Vec<&String> = packages.iter().filter(|p| native_core::waiting::list(&cli.root).contains(p)).collect();
            if !waited.is_empty() && !running_as_root() {
                bail!("{} {} waiting: forgetting {} needs root", waited.iter().map(|s| s.as_str()).collect::<Vec<_>>().join(", "), if waited.len() == 1 { "is" } else { "are" }, if waited.len() == 1 { "it" } else { "them" });
            }
            let told = as_user("buildbot").arg("cancel").args(packages).stdin(std::process::Stdio::null()).status().is_ok_and(|s| s.success());
            if !waited.is_empty() {
                native_core::waiting::forget(&cli.root, |n| packages.iter().any(|p| p == n))?;
                out!("{} {}", ui::d("no longer waiting for:"), waited.iter().map(|s| s.as_str()).collect::<Vec<_>>().join(", "));
            }
            if !told && waited.is_empty() {
                bail!("the build server didn't cancel it (see above)");
            }
            Ok(())
        }
        Cmd::First { ref package } => {
            let ok = as_user("buildbot").args(["--detach", "build", "--next", package]).stdin(std::process::Stdio::null()).status().is_ok_and(|s| s.success());
            if !ok {
                bail!("the build server didn't take it (see above)");
            }
            let _ = as_user("buildbot").args(["progress", package]).stdin(std::process::Stdio::null()).status();
            Ok(())
        }
        Cmd::Hold { ref package, ref reason } => {
            let cfg = Config::load_in(&cli.root, &cli.config)?;
            match package {
                Some(p) => Db::open_rw(&cli.db)?.hold(p, &reason.join(" ")),
                None => {
                    for h in &cfg.hold {
                        println!("{}  {}", ui::b(h), ui::d("(native.toml)"));
                    }
                    for (p, r) in Db::open(&cli.db)?.holds()? {
                        println!("{}{}", ui::b(&p), if r.is_empty() { String::new() } else { format!("  {}", ui::d(r)) });
                    }
                    Ok(())
                }
            }
        }
        Cmd::Unhold { ref package } => {
            if !Db::open_rw(&cli.db)?.unhold(package)? {
                println!("{} wasn't held {}", ui::b(package), ui::d("(holds in native.toml stay until you edit it)"));
            }
            Ok(())
        }
        Cmd::Clean { keep, dry_run } => clean(&cli, keep, dry_run),
        Cmd::Refresh { quiet } => {
            let cfg = Config::load_in(&cli.root, &cli.config)?;
            if !running_as_root() && cli.root == Path::new("/") {
                bail!("refresh writes the repo cache; run it with sudo");
            }
            if quiet {
                fetch::refresh_preview(&cfg, &cli.root, &mut |_| {})?;
                return Ok(());
            }
            refresh_shown(&cfg, &cli.root, true)?;
            let db = Db::open(&cli.db)?;
            let installed = db.packages()?;
            let mut hold = cfg.hold.clone();
            hold.extend(db.holds()?.into_keys());
            let (newest, _) = fetch::newest(&cfg, &cli.root)?;
            let n = resolve::update(&installed, &newest, &hold).map(|p| p.install.len() + p.remove.len()).unwrap_or(0);
            out!("");
            if n == 0 {
                ui::section("Up to date", "");
            } else {
                ui::section(&format!("{n} {} waiting", if n == 1 { "update" } else { "updates" }), "`update` takes them");
            }
            Ok(())
        }
        Cmd::List { upgradable: true, .. } => {
            let cfg = Config::load_in(&cli.root, &cli.config)?;
            let db = Db::open(&cli.db)?;
            let installed = db.packages()?;
            let mut hold = cfg.hold.clone();
            hold.extend(db.holds()?.into_keys());
            let (newest, _) = fetch::newest(&cfg, &cli.root)?;
            let plan = resolve::update(&installed, &newest, &hold)?;
            for i in &plan.install {
                println!("{} {} {}", ui::b(&i.sp.pkg.name), ui::d(i.old.as_deref().unwrap_or("-")), ui::c(ui::GREEN, &i.sp.pkg.version));
            }
            for r in &plan.remove {
                println!("{} {} {}", ui::b(&r.name), ui::d(&r.version), ui::c(ui::RED, "-"));
            }
            Ok(())
        }
        Cmd::List { buildinfo: true, .. } => {
            for p in Db::open(&cli.db)?.packages()? {
                println!("{} {} {}", p.name, p.version, p.arch);
            }
            Ok(())
        }
        Cmd::Missing { deps } => {
            let pkgs = Db::open(&cli.db)?.packages()?;
            let missing: Vec<&String> = deps.iter().filter(|d| !pkgs.iter().any(|p| native_core::pkginfo::parse_dep(d).satisfied_by(p))).collect();
            for d in &missing {
                println!("{d}");
            }
            if !missing.is_empty() {
                std::process::exit(127);
            }
            Ok(())
        }
        Cmd::List { explicit, deps, orphans, noted, unnoted, foreign, .. } => {
            let db = Db::open(&cli.db)?;
            let pkgs = db.packages()?;
            let in_repos: std::collections::HashSet<String> = if foreign {
                let cfg = Config::load_in(&cli.root, &cli.config)?;
                fetch::cached(&cfg, &cli.root)?.into_iter().map(|sp| sp.pkg.name).collect()
            } else {
                Default::default()
            };
            let notes = db.notes()?;
            let g = Graph::new(&pkgs);
            let orphan_set: Vec<&str> = if orphans { g.orphans() } else { vec![] };
            show::list(&pkgs, &notes, |p| {
                let note = notes.get(&p.name);
                (!explicit || p.explicit)
                    && (!deps || !p.explicit)
                    && (!orphans || orphan_set.contains(&p.name.as_str()))
                    && (!noted || note.is_some())
                    && (!unnoted || note.is_none())
                    && (!foreign || !in_repos.contains(&p.name))
            });
            Ok(())
        }
        Cmd::Mark { ref packages, dep, .. } => {
            let cfg = Config::load_in(&cli.root, &cli.config)?;
            if !running_as_root() && cli.root == Path::new("/") {
                bail!("changing the system needs root");
            }
            let _lock = tx::Lock::take(&cfg, &cli.root)?;
            let mut db = Db::open_rw(&cli.db)?;
            for name in packages {
                let Some(p) = db.package(name)? else { bail!("{name} is not installed") };
                let what = if dep { "a dependency" } else { "explicitly installed" };
                if p.explicit != dep {
                    out!("   {} {} already {what}", ui::d("·"), ui::b(name));
                    continue;
                }
                db.set_explicit(name, !dep)?;
                ui::ok(format!("{} is now {what}", ui::b(name)));
            }
            Ok(())
        }
        Cmd::Check { ref packages, full } => check(&cli, packages, full),
        Cmd::Info { package } => {
            let db = Db::open(&cli.db)?;
            let pkgs = db.packages()?;
            let g = Graph::new(&pkgs);
            match db.package(&package)? {
                Some(p) => show::info(&p, &g, db.note(&p.name)?),
                None => {
                    // Not installed: what the repos offer under that name.
                    let cfg = Config::load_in(&cli.root, &cli.config)?;
                    let repo = fetch::cached(&cfg, &cli.root)?;
                    match repo.iter().find(|sp| sp.pkg.name == package) {
                        Some(sp) => show::repo_info(sp, &g),
                        None => {
                            let tree = native_core::tree::read(&cfg, &cli.root);
                            let Some(t) = native_core::tree::find(&tree, &package) else { bail!("{package} is not installed, and neither a repo nor the official tree has it") };
                            show::tree_info(&package, t);
                        }
                    }
                }
            }
            Ok(())
        }
        Cmd::Why { package } => {
            let db = Db::open(&cli.db)?;
            let pkgs = db.packages()?;
            let g = Graph::new(&pkgs);
            let note = db.note(&package)?;
            let Some(p) = g.get(&package) else {
                match note {
                    Some(n) => println!("{} {} {}", ui::cb(ui::FROST, &package), ui::d("is not installed. Note:"), ui::c(ui::YELLOW, n)),
                    None => println!("{} {}", ui::cb(ui::FROST, &package), ui::d("is not installed")),
                }
                return Ok(());
            };
            show::why(&package, p, &g, note);
            Ok(())
        }
        Cmd::Note { package, text, clear } => {
            if clear {
                let mut db = Db::open_rw(&cli.db)?;
                if !db.clear_note(&package)? {
                    println!("{} {}", ui::b(&package), ui::d("had no note"));
                }
            } else if text.is_empty() {
                let db = Db::open(&cli.db)?;
                match db.note(&package)? {
                    Some(n) => println!("{}", ui::c(ui::YELLOW, n)),
                    None => println!("{} {}", ui::b(&package), ui::d("has no note")),
                }
            } else {
                let mut db = Db::open_rw(&cli.db)?;
                if db.package(&package)?.is_none() {
                    ui::warn(format!("{} is not installed; the note is kept for when it is", ui::b(&package)));
                }
                db.set_note(&package, &text.join(" "))?;
            }
            Ok(())
        }
        Cmd::Files { package } => {
            let db = Db::open(&cli.db)?;
            let Some(p) = db.package(&package)? else { bail!("{package} is not installed") };
            for f in p.files {
                if f.ends_with('/') {
                    println!("{}", ui::c(ui::BLUE, format!("/{f}")));
                } else {
                    println!("/{f}");
                }
            }
            Ok(())
        }
        Cmd::Owns { path } => {
            let db = Db::open(&cli.db)?;
            // A bare command name (`native owns bash`) is looked up in PATH.
            let path = match std::env::var_os("PATH") {
                Some(dirs) if path.components().count() == 1 && !path.exists() => {
                    std::env::split_paths(&dirs).map(|d| d.join(&path)).find(|p| p.exists()).unwrap_or(path)
                }
                _ => path,
            };
            let abs = std::fs::canonicalize(&path).unwrap_or(path.clone());
            let rel = abs.to_string_lossy().trim_start_matches('/').to_string();
            let owners = db.owners(&rel)?;
            if owners.is_empty() {
                bail!("no package owns /{rel}");
            }
            for o in owners {
                println!("/{rel} is owned by {}", ui::cb(ui::FROST, o));
            }
            Ok(())
        }
        Cmd::History { package, count } => {
            let db = Db::open(&cli.db)?;
            show::history(&db.history(package.as_deref(), count)?);
            Ok(())
        }
    }
}

/// Refresh every repo, showing each as it's done.
fn refresh_shown(cfg: &Config, root: &Path, preview: bool) -> Result<Vec<syncdb::SyncPkg>> {
    use std::io::Write;
    ui::section("Refreshing", "");
    let cell = 24;
    let per_row = (ui::width().saturating_sub(3) / cell).max(1);
    let mut col = 0;
    let refresh = if preview { fetch::refresh_preview } else { fetch::refresh_report };
    let (pkgs, _) = refresh(cfg, root, &mut |st| {
        let mark = if st.updated { ui::cb(ui::GREEN, "✓") } else { ui::d("·") };
        let text = format!("{mark} {} {}", ui::cb(ui::FROST, &st.name), ui::d(st.packages));
        if col == 0 {
            print!("   ");
        }
        print!("{}", ui::pad(&text, cell));
        col += 1;
        if col == per_row {
            println!();
            col = 0;
        }
        let _ = std::io::stdout().flush();
    })?;
    if col != 0 {
        println!();
    }
    Ok(pkgs)
}

fn header_stats(cfg: &Config, root: &Path, installed: &[pkginfo::Package]) -> ui::Stats {
    let cache = std::fs::read_dir(in_root(root, &cfg.cache_dir)).map(|rd| rd.flatten().filter_map(|e| e.metadata().ok()).map(|m| m.len()).sum()).unwrap_or(0);
    ui::Stats {
        packages: installed.len(),
        explicit: installed.iter().filter(|p| p.explicit).count(),
        orphans: Graph::new(installed).orphans().len(),
        apps: if root == Path::new("/") { apps::list().len() } else { 0 },
        cache,
        updates: None,
    }
}

/// Plan with `make_plan`, show the plan, ask, download, and commit.
fn transact(cli: &Cli, args: &TxArgs, header: bool, make_plan: impl FnOnce(&Config, &Db, &[pkginfo::Package]) -> Result<resolve::Plan>) -> Result<bool> {
    transact_in(cli, args, header, None, make_plan)
}

/// Ask the build server for a package no repo has: one its tree has, or else
/// one the official tree has, which it takes first (`buildbot add`). Kept for
/// this machine, and built (now if the server is free, else queued). False
/// when there is no build server here or neither tree has such a package.
/// A program run as whoever ran sudo: the SSH key that reaches the build
/// server is theirs.
fn as_user(program: &str) -> std::process::Command {
    let user = std::env::var("SUDO_USER").ok().filter(|u| running_as_root() && !u.is_empty() && u != "root");
    // sudo drops XDG_RUNTIME_DIR, which an SSH config may name (ControlPath).
    let runtime = std::env::var_os("XDG_RUNTIME_DIR").is_none().then(user_runtime).flatten();
    let mut c = match &user {
        Some(u) => {
            let mut c = std::process::Command::new("runuser");
            c.args(["-u", u, "--", program]);
            c
        }
        None => std::process::Command::new(program),
    };
    if let Some(d) = &runtime {
        c.env("XDG_RUNTIME_DIR", d);
    }
    c
}

/// Where the background request for a package from the official tree writes.
fn asked_log(name: &str) -> PathBuf {
    std::env::temp_dir().join(format!("native-asked-{name}.log"))
}

/// The last line of a background request says how it ended.
const ASKED_END: &str = "native: request ended with status ";

/// What the build server says of packages that are waited for: one line
/// each, whether to stop waiting (it's gone from the server's tree, or was
/// cancelled there), and whether its build failed. None when the server
/// can't be asked.
fn waiting_report(names: &[String]) -> Option<Vec<(String, String, bool, bool)>> {
    let out = as_user("buildbot").args(["progress", "--json"]).args(names).stdin(std::process::Stdio::null()).stderr(std::process::Stdio::null()).output().ok()?;
    let text = String::from_utf8_lossy(&out.stdout);
    let list: Vec<serde_json::Value> = text.lines().rev().find(|l| l.trim_start().starts_with('[')).and_then(|l| serde_json::from_str(l).ok())?;
    Some(
        list.iter()
            .map(|v| {
                let name = v["name"].as_str().unwrap_or_default().to_string();
                let line = match v["version"].as_str() {
                    Some(ver) => format!("{ver}: {}", v["line"].as_str().unwrap_or_default()),
                    None => v["line"].as_str().unwrap_or_default().to_string(),
                };
                let failed = v["state"].as_str() == Some("failed");
                let (name, line, let_go) = match v["state"].as_str() {
                    Some("gone") => {
                        let log = std::fs::read_to_string(asked_log(&name)).unwrap_or_default();
                        let ended = log.lines().rev().find_map(|l| l.strip_prefix(ASKED_END));
                        match ended {
                            // Still being taken from the official tree: the server may be busy.
                            None if !log.is_empty() => (name, "being taken into the build server's tree (it waits while the server is busy)".to_string(), false),
                            Some(code) if code.trim() != "0" => {
                                let why = log.lines().rev().find(|l| !l.starts_with(ASKED_END) && !l.trim().is_empty()).unwrap_or("").trim().to_string();
                                (name, format!("the build server didn't take it: {why}"), true)
                            }
                            _ => (name, "the build server doesn't have it any more (dropped)".to_string(), true),
                        }
                    }
                    Some("cancelled") => (name, line, true),
                    _ => (name, line, false),
                };
                (name, line, let_go, failed)
            })
            .collect(),
    )
}

/// The package name in a project's page: its last part, as buildbot new
/// would be told it (github.com/sharkdp/hexyl, pypi.org/project/hexyl/).
fn project_name(url: &str) -> Option<String> {
    let path = url.split_once("://")?.1.split(['?', '#']).next()?;
    let mut parts: Vec<&str> = path.split('/').skip(1).filter(|p| !p.is_empty()).collect();
    // gitlab.com/group/project/-/tree/main and the like.
    if let Some(i) = parts.iter().position(|p| *p == "-") {
        parts.truncate(i);
    }
    let last = parts.last()?.trim_end_matches(".git").to_lowercase();
    let ok = !last.is_empty() && last.chars().all(|c| c.is_ascii_alphanumeric() || "+-._@".contains(c)) && !last.starts_with(['-', '.']);
    ok.then_some(last)
}

/// The directory of whoever ran sudo, where their desktop's bus is.
fn user_runtime() -> Option<String> {
    let user = std::env::var("SUDO_USER").ok().filter(|u| running_as_root() && !u.is_empty() && u != "root")?;
    let passwd = std::fs::read_to_string("/etc/passwd").ok()?;
    let uid = passwd.lines().map(|l| l.split(':').collect::<Vec<_>>()).find(|f| f.len() > 2 && f[0] == user.as_str())?[2].to_string();
    Some(format!("/run/user/{uid}")).filter(|d| Path::new(d).is_dir())
}

/// A desktop notification for whoever ran sudo; nothing when there's no desktop.
fn notify(summary: &str, body: &str) {
    let Some(dir) = std::env::var("XDG_RUNTIME_DIR").ok().or_else(user_runtime) else { return };
    let _ = as_user("gdbus")
        .env("DBUS_SESSION_BUS_ADDRESS", format!("unix:path={dir}/bus"))
        .args(["call", "--session", "--dest", "org.freedesktop.Notifications", "--object-path", "/org/freedesktop/Notifications", "--method", "org.freedesktop.Notifications.Notify", "native", "0", "", summary, body, "[]", "{}", "int32 -1"])
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status();
}

/// Where the background watcher keeps its process id, and writes.
const WATCH_PID: &str = "/run/native-watch.pid";
const WATCH_LOG: &str = "/var/log/native-watch.log";

/// The background `native waiting --watch`, unless one runs already.
fn start_watch() {
    let pid = std::fs::read_to_string(WATCH_PID).unwrap_or_default();
    if !pid.trim().is_empty() && Path::new("/proc").join(pid.trim()).exists() {
        return;
    }
    let Ok(me) = std::env::current_exe() else { return };
    let Ok(log) = std::fs::OpenOptions::new().create(true).append(true).open(WATCH_LOG) else { return };
    let _ = std::process::Command::new("setsid")
        .arg("-f")
        .arg(me)
        .args(["waiting", "--watch"])
        .stdin(std::process::Stdio::null())
        .stdout(log.try_clone().map(std::process::Stdio::from).unwrap_or_else(|_| std::process::Stdio::null()))
        .stderr(std::process::Stdio::from(log))
        .status();
}

/// Every few minutes: install what is waited for and published since, and
/// say so on the desktop. A package that would take another one's place is
/// left for `native install` to ask about. Ends when nothing waits, or a
/// day on (the next `native update` takes it from there).
fn watch(cli: &Cli) -> Result<()> {
    if !running_as_root() {
        bail!("installing needs root");
    }
    let pid = std::fs::read_to_string(WATCH_PID).unwrap_or_default();
    if !pid.trim().is_empty() && pid.trim() != std::process::id().to_string() && Path::new("/proc").join(pid.trim()).exists() {
        return Ok(());
    }
    std::fs::write(WATCH_PID, format!("{}\n", std::process::id()))?;
    let started = std::time::Instant::now();
    let mut told = std::collections::HashSet::new();
    let args = TxArgs { dry_run: false, yes: true, download_only: false, nodeps: 0, assume_installed: vec![], overwrite: vec![], dbonly: false, noscriptlet: false };
    while started.elapsed() < std::time::Duration::from_secs(24 * 3600) {
        std::thread::sleep(std::time::Duration::from_secs(120));
        let installed: Vec<String> = Db::open(&cli.db).and_then(|db| db.packages()).map(|ps| ps.into_iter().map(|p| p.name).collect()).unwrap_or_default();
        let waiting: Vec<String> = native_core::waiting::list(&cli.root).into_iter().filter(|n| !installed.contains(n) && !told.contains(&format!("left {n}"))).collect();
        if waiting.is_empty() {
            break;
        }
        let Ok(cfg) = Config::load_in(&cli.root, &cli.config) else { continue };
        let Ok(repo) = fetch::refresh(&cfg, &cli.root) else { continue };
        let ready: Vec<String> = waiting.iter().filter(|n| repo.iter().any(|sp| &sp.pkg.name == *n)).cloned().collect();
        if !ready.is_empty() {
            let mut replaces = vec![];
            let done = transact(cli, &args, false, |_, _, installed| {
                let plan = resolve::install(installed, &repo, &ready)?;
                if !plan.remove.is_empty() {
                    replaces = plan.remove.iter().map(|r| r.name.clone()).collect();
                    bail!("it would remove {}", replaces.join(", "));
                }
                Ok(plan)
            });
            match done {
                Ok(_) => {
                    native_core::waiting::forget(&cli.root, |n| ready.iter().any(|r| r == n))?;
                    notify(&format!("{} installed", ready.join(", ")), "Built on the build server and installed.");
                }
                Err(_) if !replaces.is_empty() => {
                    for n in &ready {
                        told.insert(format!("left {n}"));
                    }
                    notify(&format!("{} is ready", ready.join(", ")), &format!("It replaces {}: sudo native install {}", replaces.join(", "), ready.join(" ")));
                }
                // Another native is running, or the download failed: next time.
                Err(e) => err!("{e:#}"),
            }
        }
        let still: Vec<String> = waiting.iter().filter(|n| !ready.contains(n)).cloned().collect();
        if still.is_empty() {
            continue;
        }
        for (name, line, let_go, failed) in waiting_report(&still).unwrap_or_default() {
            if let_go {
                native_core::waiting::forget(&cli.root, |n| n == name)?;
                notify(&format!("{name} won't be installed"), &line);
            } else if failed && told.insert(format!("{name} {line}")) {
                notify(&format!("{name} failed to build"), &format!("{line}. It installs itself if a later build works."));
            }
        }
    }
    let _ = std::fs::remove_file(WATCH_PID);
    Ok(())
}

/// `native install --wait`: what each package is doing on the build server
/// until the background watcher has installed it.
fn wait_for(cli: &Cli, names: &[String]) {
    err!("{} waiting here; Ctrl+C stops waiting, and {} still installs itself", ui::cb(ui::FROST, "::"), names.join(", "));
    let mut last = std::collections::HashMap::new();
    loop {
        let installed: Vec<String> = Db::open(&cli.db).and_then(|db| db.packages()).map(|ps| ps.into_iter().map(|p| p.name).collect()).unwrap_or_default();
        let listed = native_core::waiting::list(&cli.root);
        let open: Vec<String> = names.iter().filter(|n| last.get(*n).is_none_or(|l: &String| l != "done")).cloned().collect();
        for n in &open {
            if installed.contains(n) {
                out!("{} {n} installed", ui::c(ui::GREEN, "✓"));
                last.insert(n.clone(), "done".to_string());
            } else if !listed.contains(n) {
                out!("{} {n}: no longer waited for (`native waiting`)", ui::c(ui::YELLOW, "!"));
                last.insert(n.clone(), "done".to_string());
            }
        }
        let open: Vec<String> = names.iter().filter(|n| last.get(*n).is_none_or(|l| l != "done")).cloned().collect();
        if open.is_empty() {
            return;
        }
        for (name, line, ..) in waiting_report(&open).unwrap_or_default() {
            if last.get(&name) != Some(&line) {
                out!("{}  {}", ui::b(&name), ui::d(&line));
                last.insert(name, line);
            }
        }
        std::thread::sleep(std::time::Duration::from_secs(30));
    }
}

fn ask_buildbot(name: &str, tree: &[native_core::tree::TreePkg], yes: bool) -> bool {
    let command = as_user;
    let ask = |question: String| {
        if yes || !std::io::stdin().is_terminal() {
            return true;
        }
        eprint!("{} {} {} ", ui::cb(ui::FROST, "::"), ui::b(&question), ui::d("[y/N]"));
        let mut answer = String::new();
        std::io::stdin().read_line(&mut answer).is_ok() && matches!(answer.trim(), "y" | "Y" | "yes")
    };
    let run = |args: &[&str], quiet: bool| {
        let mut c = command("buildbot");
        c.args(args).stdin(std::process::Stdio::null());
        if quiet {
            c.stdout(std::process::Stdio::null()).stderr(std::process::Stdio::null());
        }
        c.status().is_ok_and(|s| s.success())
    };
    if !run(&["show", name, "--json"], true) {
        let Some(t) = native_core::tree::find(tree, name) else { return false };
        if !t.needs.is_empty() {
            err!("{} {} needs {}", ui::c(ui::YELLOW, "warning:"), t.name, t.needs);
        }
        if !t.source.is_empty() {
            // A submission: buildbot shows its build file, and what changed,
            // and asks before taking it. That has to be read, so not in the background.
            err!("{} {name} is a user submission ({}): the build server shows its build file before taking it", ui::cb(ui::FROST, "::"), t.source);
            let mut c = command("buildbot");
            c.args(["add", &t.source]);
            if !c.status().is_ok_and(|s| s.success()) || !run(&["set", name, "keep", "on"], true) {
                return false;
            }
            run(&["--detach", "build", name], false);
            return true;
        }
        if !ask(format!("{name} is in the official tree, not on the build server. Have the server take {} from there and build it?", t.name)) {
            return false;
        }
        // Taking it from the tree can take minutes (the first time, the server
        // fetches the whole tree), and waits while the server is busy: all of
        // it goes on in the background.
        let log = asked_log(name);
        let Ok(out) = std::fs::File::create(&log) else { return false };
        // On the list before the request starts, which looks for it there.
        if native_core::waiting::add(Path::new("/"), &[name.to_string()]).is_err() {
            return false;
        }
        let user = std::env::var("SUDO_USER").ok().filter(|u| running_as_root() && !u.is_empty() && u != "root");
        if let Some(u) = &user {
            let _ = std::process::Command::new("chown").args([u.as_str(), &log.to_string_lossy()]).status();
        }
        let started = command("setsid")
            // A `native cancel` before the server took it: it isn't kept or built.
            .args(["-f", "sh", "-c", r#"buildbot add "$1" && grep -qxF "$2" /var/lib/native/waiting && buildbot set "$2" keep on && buildbot --detach build "$2"; echo "$3$?""#, "sh", &t.name, name, ASKED_END])
            .stdin(std::process::Stdio::null())
            .stdout(out.try_clone().map(std::process::Stdio::from).unwrap_or_else(|_| std::process::Stdio::null()))
            .stderr(std::process::Stdio::from(out))
            .status()
            .is_ok_and(|s| s.success());
        if started {
            err!("{} the build server takes {} from the official tree and builds it, in the background (log: {})", ui::cb(ui::FROST, "::"), t.name, log.display());
        }
        return started;
    }
    if !ask(format!("{name} is on the build server but not built yet. Have it built?")) {
        return false;
    }
    err!("{} {name} is not published yet: asking the build server for it", ui::cb(ui::FROST, "::"));
    if !run(&["set", name, "keep", "on"], true) {
        return false;
    }
    // In the background: queued behind what the server is doing, or started
    // now. The repo says when it's in; `native update` installs it then.
    run(&["--detach", "build", name], false);
    true
}

/// `transact`, on an app's root when `app` names one: its own files and
/// database, the system's config, downloads and lock.
fn transact_in(cli: &Cli, args: &TxArgs, header: bool, app: Option<&str>, make_plan: impl FnOnce(&Config, &Db, &[pkginfo::Package]) -> Result<resolve::Plan>) -> Result<bool> {
    let started = std::time::Instant::now();
    let mut cfg = Config::load_in(&cli.root, &cli.config)?;
    if app.is_some() {
        cfg.skip.extend(apps::SKIP.iter().map(|s| s.to_string()));
    } else if !cfg.prefer.is_empty() {
        resolve::prefer(cfg.prefer.iter().cloned());
    }
    if !args.dry_run && !running_as_root() && (cli.root == Path::new("/") || app.is_some()) {
        bail!("changing the system needs root");
    }
    let root = app.map(apps::root).unwrap_or_else(|| cli.root.clone());
    let mut db_path = app.map(apps::db_path).unwrap_or_else(|| cli.db.clone());
    // Held from before planning through the commit, so the plan can't go stale.
    let _lock = if args.dry_run { None } else { Some(tx::Lock::take(&cfg, &cli.root)?) };
    // A look at an app not installed yet: an empty database of its own.
    let scratch = (args.dry_run && !db_path.exists()).then(|| std::env::temp_dir().join(format!("native-look-{}.db", std::process::id())));
    if let Some(s) = &scratch {
        db_path = s.clone();
    } else if let Some(d) = db_path.parent() {
        std::fs::create_dir_all(d)?;
    }
    let mut db = if args.dry_run && scratch.is_none() { Db::open(&db_path)? } else { Db::open_rw(&db_path)? };
    let _cleanup = Cleanup(scratch);
    let installed = db.packages()?;
    resolve::relax(resolve::Relax { nodeps: args.nodeps, assume: args.assume_installed.iter().map(|s| resolve::assumed(s)).collect() });
    if header && app.is_none() {
        ui::header(&header_stats(&cfg, &cli.root, &installed));
    }
    let plan = make_plan(&cfg, &db, &installed).map_err(|e| {
        let text = format!("{e:#}");
        let words: Vec<&str> = text.split_whitespace().map(|w| pkginfo::dep_name(w.trim_end_matches([',', ':', ';']))).collect();
        if let Some(w) = words.iter().find(|w| fetch::hidden(w)) {
            e.context(format!("{w} is in `never` in native.toml, so native won't install it"))
        } else {
            e
        }
    })?;
    if !plan.notes.is_empty() {
        out!("");
    }
    for n in &plan.notes {
        ui::warn(n);
    }
    if plan.purge {
        let going = tx::purged_configs(&cfg, &root, &db, &plan)?;
        let w = going.iter().map(|g| g.path.len()).max().unwrap_or(0);
        for g in &going {
            let changed = if g.changed { ui::c(ui::YELLOW, "  changed") } else { String::new() };
            out!("     {:w$}  {}{changed}", g.path, ui::d(&g.package));
        }
        if going.is_empty() {
            out!("     {}", ui::d("none of these packages has a config file here"));
        }
    }
    if !plan.notes.is_empty() || plan.purge {
        out!("");
    }
    if plan.is_empty() {
        if header && app.is_none() {
            ui::section("Up to date", &format!("checked in {:.1}s", started.elapsed().as_secs_f64()));
            out!("   {}", ui::d("nothing newer in any repo"));
        } else {
            ui::ok("nothing to do");
        }
        return Ok(false);
    }
    let to_download: u64 = plan
        .install
        .iter()
        .filter(|i| i.sp.repo != LOCAL && !in_root(&cli.root, &cfg.cache_dir).join(&i.sp.filename).exists())
        .map(|i| i.sp.csize)
        .sum();
    show::plan(&plan, to_download);
    if args.dry_run {
        return Ok(false);
    }
    if !args.yes && std::io::stdin().is_terminal() {
        eprint!("\n{} {} {} ", ui::cb(ui::FROST, "::"), ui::b("Proceed?"), ui::d("[Y/n]"));
        let mut answer = String::new();
        std::io::stdin().read_line(&mut answer)?;
        if !matches!(answer.trim(), "" | "y" | "Y" | "yes") {
            bail!("stopped; nothing was changed");
        }
    }
    out!("");
    native_core::log::open(&in_root(&cli.root, &cfg.log_file));
    native_core::log::write("NATIVE", &format!("Running 'native {}'", std::env::args().skip(1).collect::<Vec<_>>().join(" ")));
    let files = download_all(&cfg, &cli.root, &plan, to_download)?;
    if args.download_only {
        ui::section("Downloaded", &format!("{} files in the cache; nothing installed", files.len()));
        return Ok(false);
    }
    // A daemon that would come with only a systemd unit stops everything, before
    // any change: its build file needs patching first. Sandboxed apps run no daemons.
    if app.is_none() {
        let mut old_units: std::collections::HashSet<(String, String)> = std::collections::HashSet::new();
        for i in plan.install.iter().filter(|i| i.old.is_some()) {
            if let Some(p) = db.package(&i.sp.pkg.name)? {
                old_units.extend(p.files.into_iter().filter(|f| native_core::services::is_unit(f)).map(|f| (p.name.clone(), f)));
            }
        }
        let paths: Vec<&Path> = plan.install.iter().filter_map(|i| files.get(&i.sp.pkg.name).map(|p| p.as_path())).collect();
        let unrun = native_core::services::in_packages(&paths, &cfg.services, &old_units)?;
        if !unrun.is_empty() {
            let lines: Vec<String> = unrun
                .iter()
                .map(|u| format!("{}: {} runs {} {}", u.package, u.unit, u.program, if u.timer { "on a schedule" } else { "as a service" }))
                .collect();
            let dirs: Vec<String> = cfg.services.iter().map(|d| d.display().to_string()).collect();
            bail!(
                "nothing was changed: these daemons come with only a systemd unit:\n  {}\nPatch its package.build in buildbot's tree first: ship a service for it (in {}), or leave the unit out",
                lines.join("\n  "),
                dirs.join(" or ")
            );
        }
    }
    let out = tx::commit(&cfg, &root, &mut db, &plan, &files, &tx::Options {
            run_scripts: true,
            command: std::env::args().skip(1).collect::<Vec<_>>().join(" "),
            no_scriptlets: args.noscriptlet,
            db_only: args.dbonly,
            overwrite: args.overwrite.iter().map(|g| g.trim_start_matches('/').to_string()).collect(),
            store: app.map(|_| apps::store()),
        })?;
    for c in &out.merged_configs {
        ui::ok(format!("{c}: the new default's changes are in your copy; yours before is {c}.bak"));
    }
    for c in &out.kept_configs {
        ui::warn(format!("kept your {c}; the new default is /{}{c}  {}", tx::DEFAULTS, ui::d("(native diff)")));
    }
    for c in &out.saved_configs {
        ui::warn(format!("your changed config was kept as {c}"));
    }
    let mut counts: BTreeMap<&str, usize> = BTreeMap::new();
    for i in &plan.install {
        let k = match (&i.old, &i.why) {
            (_, resolve::Why::Rebuild) => "rebuilt",
            (Some(o), _) if o == &i.sp.pkg.version => "reinstalled",
            (Some(o), _) if version::vercmp(&i.sp.pkg.version, o).is_lt() => "downgraded",
            (Some(_), _) => "upgraded",
            (None, _) => "installed",
        };
        *counts.entry(k).or_default() += 1;
    }
    if !plan.remove.is_empty() {
        counts.insert("removed", plan.remove.len());
    }
    let parts: Vec<String> = counts.iter().map(|(k, n)| format!("{n} {k}")).collect();
    out!("");
    // A new package's optional dependencies, an upgrade's new ones.
    let have: std::collections::HashSet<String> = db.packages().map(|v| v.into_iter().map(|p| p.name).collect()).unwrap_or_default();
    for i in &plan.install {
        let before: Vec<&String> = installed.iter().find(|p| p.name == i.sp.pkg.name).map(|p| p.optdepends.iter().collect()).unwrap_or_default();
        let fresh: Vec<&String> = i.sp.pkg.optdepends.iter().filter(|o| !before.contains(o)).collect();
        if fresh.is_empty() {
            continue;
        }
        out!("");
        ui::section(&format!("{} for {}", if i.old.is_some() { "New optional dependencies" } else { "Optional dependencies" }, i.sp.pkg.name), "");
        for o in fresh {
            let name = o.split([':', '<', '>', '=']).next().unwrap_or(o).trim();
            out!("   {o}{}", if have.contains(name) { format!(" {}", ui::d("[installed]")) } else { String::new() });
        }
    }
    native_core::log::write("NATIVE", "transaction completed");
    ui::section("Done", &format!("{:.1}s", started.elapsed().as_secs_f64()));
    out!("   {}", ui::b(parts.join(" · ")));
    // The cache cleanup weighs what the system has; an app's root alone would mislead it.
    if cfg.auto_clean && app.is_none() {
        match db.packages().and_then(|now| prune_cache(&cfg, &cli.root, &now, cfg.cache_keep, false)) {
            Ok((n, freed)) if n > 0 => out!("   {}", ui::d(format!("cache: removed {n} old package files, {}", human(freed as i64)))),
            Ok(_) => {}
            Err(e) => ui::warn(format!("cleaning the package cache failed: {e:#}")),
        }
    }
    Ok(true)
}

/// `native sandbox`: each package into its own root, then off the system if it was there.
fn sandbox(cli: &Cli, packages: &[String], tx: &TxArgs) -> Result<()> {
    if !tx.dry_run && running_as_root() {
        // One stopped partway before (Ctrl+C mid-download): start clean.
        let _lock = tx::Lock::take(&Config::load_in(&cli.root, &cli.config)?, &cli.root)?;
        apps::remove_empty();
    }
    let global = apps::global()?;
    let host: Vec<String> = Db::open(&cli.db)?.packages()?.into_iter().map(|p| p.name).collect();
    for name in packages {
        let mut app = apps::load(name)?;
        // A program with no launcher is a terminal one: plain settings give it
        // no screen, sound or GPU (and so none of the GPU's drivers).
        let terminal = !apps::known(name) && Db::open(&cli.db)?.package(&app.package)?.is_some_and(|p| !p.files.iter().any(|f| f.starts_with("usr/share/applications/") && f.ends_with(".desktop")));
        if terminal {
            app.allow = apps::Allow::default();
        }
        resolve::prefer(host.iter().chain(&global.prefer).chain(&app.prefer).cloned());
        let wanted = app.packages(&global);
        out!("");
        ui::section(&format!("Sandboxed {name}"), &format!("{} · {}", app.id, apps::root(name).display()));
        let done = transact_in(cli, tx, false, Some(name), |cfg, _db, installed| {
            // The newest lists: an app's root has its own libraries, so it
            // needn't wait for the system's next update. A repo midway through
            // a rebuild can make them inconsistent: then the system's lists.
            let newest = fetch::newest(cfg, &cli.root).map(|(r, _)| r).or_else(|_| fetch::refresh(cfg, &cli.root));
            let mut plan = match newest.and_then(|r| resolve::install(installed, &resolve::app_repo(&r), &wanted)) {
                Ok(p) => p,
                Err(e) => {
                    let repo = fetch::cached(cfg, &cli.root)?;
                    resolve::install(installed, &resolve::app_repo(&repo), &wanted).map_err(|_| e)?
                }
            };
            plan.install.retain(|i| i.old.as_deref() != Some(i.sp.pkg.version.as_str()));
            Ok(plan)
        });
        // Nothing went in (an error, or the answer was no): no empty root left behind.
        let empty = || Db::open(&apps::db_path(name)).and_then(|d| d.packages()).is_ok_and(|p| p.is_empty());
        let done = match done {
            Ok(d) => d,
            Err(e) => {
                if empty() {
                    let _ = std::fs::remove_dir_all(apps::root(name));
                }
                return Err(e);
            }
        };
        if !tx.dry_run && empty() {
            let _ = std::fs::remove_dir_all(apps::root(name));
            continue;
        }
        if tx.dry_run {
            continue;
        }
        if !apps::known(name) {
            apps::save(&app)?;
            let what = if terminal { "a terminal program: no screen, sound or GPU" } else { "the screen, sound and the GPU" };
            ui::ok(format!("plain settings written to {}/{name}.toml: {what}", apps::SETTINGS));
        }
        apps::prepare(name)?;
        let exported = apps::export(&app)?;
        let launchers = exported.iter().filter(|p| p.extension().is_some_and(|x| x == "desktop")).count();
        ui::ok(format!("{name}: {launchers} launcher(s); start it from your launcher or with `native run {name}`"));
        let _ = done;
        // On the system too: it moves, with what only it needed.
        let host = Db::open(&cli.db)?.packages()?;
        if host.iter().any(|p| p.name == app.package) {
            let how = resolve::RemoveHow { cascade: false, purge: false, keep_deps: false, nodeps: false, force: false };
            let pkg = vec![app.package.clone()];
            if let Err(e) = transact(cli, tx, false, |cfg, _db, installed| resolve::remove(installed, &pkg, how, &cfg.protect)) {
                ui::warn(format!("{} stays on the system too: {e:#}", app.package));
            }
        }
    }
    if !tx.dry_run {
        let (n, freed) = apps::prune_store();
        if n > 0 {
            out!("   {}", ui::d(format!("store: {n} files no app uses any more, {}", human(freed as i64))));
        }
    }
    Ok(())
}

/// `native unsandbox`: each app's package back on the system, its root gone.
fn unsandbox(cli: &Cli, names: &[String], delete: bool, tx: &TxArgs) -> Result<()> {
    for name in names {
        if !apps::list().contains(name) {
            bail!("no app called {name} (native apps lists them)");
        }
        let app = apps::load(name)?;
        let pkg = vec![app.package.clone()];
        if delete {
            if !tx.dry_run && !running_as_root() {
                bail!("deleting an app needs root");
            }
        } else {
            transact(cli, tx, false, |cfg, _db, installed| {
                let repo = fetch::cached(cfg, &cli.root).or_else(|_| fetch::refresh(cfg, &cli.root))?;
                resolve::install(installed, &repo, &pkg)
            })?;
        }
        if tx.dry_run {
            continue;
        }
        apps::unexport(name)?;
        anyhow::Context::with_context(std::fs::remove_dir_all(apps::root(name)), || format!("deleting {}", apps::root(name).display()))?;
        if delete {
            ui::ok(format!("{name} deleted; its data stays in ~/.var/app/{}", app.id));
        } else {
            ui::ok(format!("{name} is back on the system; its data stays in ~/.var/app/{}", app.id));
        }
    }
    if !tx.dry_run {
        apps::prune_store();
    }
    Ok(())
}

/// After the system's update, every app's root, from the same repo lists.
fn update_apps(cli: &Cli, tx: &TxArgs) -> Result<()> {
    let names = apps::list();
    if names.is_empty() || cli.root != Path::new("/") {
        return Ok(());
    }
    let global = apps::global()?;
    let host: Vec<String> = Db::open(&cli.db)?.packages()?.into_iter().map(|p| p.name).collect();
    let cfg = Config::load_in(&cli.root, &cli.config)?;
    let lists = fetch::cached(&cfg, &cli.root)?;
    let prefer = |app: &apps::App| resolve::prefer(host.iter().chain(&global.prefer).chain(&app.prefer).cloned());
    // A look at every app first: apps taking the same packages share a line.
    let mut current = vec![];
    let mut groups: Vec<(String, Vec<String>)> = vec![];
    for name in &names {
        let app = apps::load(name)?;
        prefer(&app);
        let db = Db::open(&apps::db_path(name))?;
        let hold: Vec<String> = db.holds()?.into_keys().collect();
        let plan = resolve::update(&db.packages()?, &resolve::app_repo(&lists), &hold)?;
        let ahead = plan.notes.iter().filter(|n| n.contains("(`update --downgrade` reverts)")).count();
        if plan.is_empty() {
            if ahead > 0 {
                current.push(format!("{name} ({ahead} ahead of the repos)"));
            } else {
                current.push(name.clone());
            }
            if !tx.dry_run {
                apps::prepare(name)?;
            }
            continue;
        }
        let mut what: Vec<String> = plan.install.iter().map(|i| format!("{} {}", i.sp.pkg.name, i.sp.pkg.version)).collect();
        what.extend(plan.remove.iter().map(|r| format!("{} removed", r.name)));
        let what = what.join(", ");
        match groups.iter_mut().find(|(w, _)| *w == what) {
            Some((_, apps)) => apps.push(name.clone()),
            None => groups.push((what, vec![name.clone()])),
        }
    }
    if groups.is_empty() && current.is_empty() {
        return Ok(());
    }
    let started = std::time::Instant::now();
    let changing: usize = groups.iter().map(|(_, a)| a.len()).sum();
    // Asking before each one needs its whole plan on screen.
    let ask = !tx.dry_run && !tx.yes && std::io::stdin().is_terminal();
    if changing > 0 {
        out!("");
        ui::section("Sandboxed", &format!("{changing} to update · {} up to date", current.len()));
    }
    let w = groups.iter().map(|(_, a)| a.join(", ").len()).max().unwrap_or(0).max("up to date".len()).min(40);
    for (what, members) in &groups {
        // A long plan as its count and how it starts: an app's own system is a hundred packages.
        let parts: Vec<&str> = what.split(", ").collect();
        let shown = if parts.len() > 6 { format!("{} packages: {}, …", parts.len(), parts[..4].join(", ")) } else { what.clone() };
        out!("   {}  {}", ui::pad(&ui::b(members.join(", ")), w), ui::d(&shown));
        if tx.dry_run {
            continue;
        }
        for name in members {
            let app = apps::load(name)?;
            prefer(&app);
            if !ask {
                ui::capture();
            }
            let changed = transact_in(cli, tx, false, Some(name), |cfg, db, installed| {
                let repo = fetch::cached(cfg, &cli.root)?;
                let repo = resolve::app_repo(&repo);
                let hold: Vec<String> = db.holds()?.into_keys().collect();
                let mut plan = resolve::update(installed, &repo, &hold)?;
                plan.notes.retain(|n| !n.contains("(`update --downgrade` reverts)"));
                Ok(plan)
            });
            // The detail only when it went wrong.
            let detail = ui::captured();
            if changed.is_err() {
                out!("");
                ui::section(&format!("Sandboxed {name}"), "");
                print!("{detail}");
            }
            let changed = changed?;
            // Every time, not only on a change: a newer native's fixes reach every app.
            apps::prepare(name)?;
            if changed {
                apps::export(&app)?;
            }
        }
    }
    if changing > 0 && !current.is_empty() {
        out!("   {}  {}", ui::pad(&ui::d("up to date"), w), ui::d(current.join(", ")));
    }
    if changing > 0 && !tx.dry_run {
        out!("   {}", ui::d(format!("done in {:.1}s", started.elapsed().as_secs_f64())));
    }
    if !tx.dry_run {
        let _lock = tx::Lock::take(&Config::load_in(&cli.root, &cli.config)?, &cli.root)?;
        apps::remove_empty();
        apps::prune_store();
    }
    Ok(())
}

/// Deletes a scratch file when dropped.
struct Cleanup(Option<PathBuf>);

impl Drop for Cleanup {
    fn drop(&mut self) {
        if let Some(p) = &self.0 {
            let _ = std::fs::remove_file(p);
        }
    }
}

/// Fetch every package in the plan, `cfg.downloads` at a time.
fn download_all(cfg: &Config, root: &Path, plan: &resolve::Plan, total_bytes: u64) -> Result<std::collections::HashMap<String, PathBuf>> {
    use std::sync::Mutex;
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
    let queue: Vec<&syncdb::SyncPkg> = plan.install.iter().map(|i| &i.sp).collect();
    if queue.is_empty() {
        return Ok(Default::default());
    }
    let next = AtomicUsize::new(0);
    let done = AtomicUsize::new(0);
    let finished = AtomicBool::new(false);
    let results = Mutex::new(std::collections::HashMap::new());
    let errors = Mutex::new(vec![]);
    let base = fetch::DOWNLOADED.load(Ordering::Relaxed);
    let bar = ui::Bar::new("Downloading");
    std::thread::scope(|s| {
        s.spawn(|| {
            while !finished.load(Ordering::Relaxed) {
                bar.draw(done.load(Ordering::Relaxed), queue.len(), fetch::DOWNLOADED.load(Ordering::Relaxed) - base, total_bytes);
                std::thread::sleep(std::time::Duration::from_millis(80));
            }
        });
        let workers: Vec<_> = (0..cfg.downloads.clamp(1, 64))
            .map(|_| {
                s.spawn(|| {
                    loop {
                        let i = next.fetch_add(1, Ordering::SeqCst);
                        let Some(sp) = queue.get(i) else { break };
                        let r = if sp.repo == LOCAL { fetch::keep_local(cfg, root, Path::new(&sp.filename)) } else { fetch::package(cfg, root, sp) };
                        match r {
                            Ok(p) => {
                                results.lock().unwrap().insert(sp.pkg.name.clone(), p);
                            }
                            Err(e) => errors.lock().unwrap().push(format!("{}: {e:#}", sp.pkg.name)),
                        }
                        done.fetch_add(1, Ordering::SeqCst);
                    }
                })
            })
            .collect();
        for w in workers {
            let _ = w.join();
        }
        finished.store(true, Ordering::Relaxed);
    });
    bar.finish(queue.len(), fetch::DOWNLOADED.load(Ordering::Relaxed) - base);
    let errors = errors.into_inner().unwrap();
    if !errors.is_empty() {
        bail!("downloads failed, nothing was changed:\n  {}", errors.join("\n  "));
    }
    Ok(results.into_inner().unwrap())
}

/// Config files that differ from the package default, or one file's diff.
fn diff(cli: &Cli, path: Option<&Path>) -> Result<()> {
    let db = Db::open(&cli.db)?;
    let defaults = |f: &str| in_root(&cli.root, &Path::new("/").join(tx::DEFAULTS).join(f));
    if let Some(path) = path {
        let rel = path.to_string_lossy().trim_start_matches('/').to_string();
        let def = defaults(&rel);
        if !def.exists() {
            bail!("no default for /{rel} (not a package config file, or its package predates native: reinstalling it adds the default)");
        }
        let status = std::process::Command::new("diff").arg("-u").arg("--label").arg(format!("default /{rel}")).arg("--label").arg(format!("yours /{rel}")).arg(&def).arg(in_root(&cli.root, path)).status()?;
        if status.code() == Some(0) {
            ui::ok(format!("/{rel} is the same as the default"));
        }
        return Ok(());
    }
    let (mut changed, mut missing, mut no_default) = (vec![], vec![], vec![]);
    for p in db.packages()? {
        for (f, _) in &p.backup {
            let mine = in_root(&cli.root, &Path::new("/").join(f));
            let def = defaults(f);
            if !mine.exists() {
                missing.push(format!("/{f}  ({})", p.name));
            } else if !def.exists() {
                no_default.push(format!("/{f}"));
            } else if tx::md5_file(&mine).ok() != tx::md5_file(&def).ok() {
                changed.push(format!("/{f}  {}", ui::d(format!("({})", p.name))));
            }
        }
    }
    for c in &changed {
        println!("{}  {c}", ui::c(ui::YELLOW, "changed"));
    }
    for m in &missing {
        println!("{}  {m}", ui::c(ui::RED, "deleted"));
    }
    if !no_default.is_empty() {
        println!("{}", ui::d(format!("({} config files have no default to compare yet; reinstalling their packages adds them)", no_default.len())));
    }
    // Copies an upgrade once left beside a config file.
    let mut stray = vec![];
    let etc = in_root(&cli.root, Path::new("/etc"));
    let mut stack = vec![etc];
    while let Some(d) = stack.pop() {
        let Ok(rd) = std::fs::read_dir(&d) else { continue };
        for e in rd.flatten() {
            let p = e.path();
            if e.file_type().is_ok_and(|t| t.is_dir()) {
                stack.push(p);
            } else if p.extension().is_some_and(|x| x == "pacnew" || x == "pacsave" || x == "saved") {
                stray.push(p.strip_prefix(&cli.root).map(|r| format!("/{}", r.display())).unwrap_or_default());
            }
        }
    }
    stray.sort();
    for s in stray {
        println!("{} {s}", ui::c(ui::ORANGE, "leftover"));
    }
    Ok(())
}

/// A package file on disk, as something a plan can install.
fn local_sp(cfg: &Config, path: &Path) -> Result<syncdb::SyncPkg> {
    let mut pf = pkgfile::PkgFile::read(path)?;
    cfg.adapt(&mut pf.info);
    Ok(syncdb::SyncPkg { repo: LOCAL.into(), filename: path.to_string_lossy().into(), csize: path.metadata()?.len(), sha256: String::new(), pkg: pf.info })
}

/// The plan that reverses the last transaction, and the packages it takes
/// back to older versions (to hold, so the next update doesn't redo it).
fn undo_plan(cfg: &Config, root: &Path, db: &Db, installed: &[pkginfo::Package]) -> Result<(resolve::Plan, Vec<String>)> {
    let Some(t) = db.last_tx()? else { bail!("native hasn't made any changes yet") };
    ui::section(&format!("Undoing transaction {}", t.id), &format!("{}{}", t.command, if t.status == "done" { String::new() } else { format!(", which was {}", t.status) }));
    let index = fetch::cache_index(cfg, root);
    // Not cached: forge keeps older versions on its server.
    let remote = std::cell::OnceCell::new();
    let find = |name: &str, ver: &str| match index.iter().find(|c| c.name == name && c.version == ver) {
        Some(c) => Some(c.path.clone()),
        None => remote
            .get_or_init(|| fetch::remote_index(cfg))
            .iter()
            .find(|r: &&fetch::Remote| r.name == name && r.version == ver)
            .and_then(|r| fetch::fetch_remote(cfg, root, r).ok()),
    };
    let mut installs = vec![];
    let mut removes = vec![];
    let mut hold = vec![];
    let mut missing = vec![];
    let mut skipped = vec![];
    for (action, pkg, old, new, explicit) in t.changes.iter().rev() {
        let old = old.as_deref().unwrap_or("");
        match action.as_str() {
            "installed" => removes.push(pkg.clone()),
            "removed" | "upgraded" | "downgraded" => match find(pkg, old) {
                Some(path) => {
                    let explicit = installed.iter().find(|p| &p.name == pkg).map(|p| p.explicit).unwrap_or(*explicit);
                    installs.push((local_sp(cfg, &path)?, explicit));
                    // Going back to an older version: held, or the next update redoes it.
                    if action == "upgraded" || (action != "removed" && new.as_deref().is_some_and(|n| version::vercmp(old, n).is_lt())) {
                        hold.push(pkg.clone());
                    }
                }
                None => missing.push(format!("{pkg} {old}")),
            },
            _ => skipped.push(pkg.clone()),
        }
    }
    if !missing.is_empty() {
        bail!("can't undo: these versions are neither cached nor on the build server any more: {}", missing.join(", "));
    }
    if !skipped.is_empty() {
        println!("   {}", ui::d(format!("reinstalls can't be undone, the same version is all there is: {}", skipped.join(", "))));
    }
    let repo = fetch::cached(cfg, root).unwrap_or_default();
    Ok((resolve::revert(installed, &repo, installs, &removes)?, hold))
}

fn hold_after(cli: &Cli, packages: &[String], why: &str) -> Result<()> {
    if packages.is_empty() {
        return Ok(());
    }
    let mut db = Db::open_rw(&cli.db)?;
    for p in packages {
        db.hold(p, why)?;
    }
    ui::ok(format!("held so updates leave them: {}  {}", packages.iter().map(ui::b).collect::<Vec<_>>().join(" "), ui::d("(native unhold <name> when you're ready)")));
    Ok(())
}

/// Remove cached package files: never an installed version, and `keep`
/// older versions of each package stay for undo and downgrade.
fn clean(cli: &Cli, keep: Option<usize>, dry_run: bool) -> Result<()> {
    let cfg = Config::load_in(&cli.root, &cli.config)?;
    let keep = keep.unwrap_or(cfg.cache_keep);
    let _lock = if dry_run { None } else { Some(tx::Lock::take(&cfg, &cli.root)?) };
    let installed = match Db::open(&cli.db) {
        Ok(db) => db.packages()?,
        Err(_) => vec![],
    };
    let (files, freed) = prune_cache(&cfg, &cli.root, &installed, keep, dry_run)?;
    let what = format!("{} {} files, {}", if dry_run { "would remove" } else { "removed" }, ui::b(files), ui::b(human(freed as i64)));
    if dry_run || files == 0 {
        println!("   {what}");
    } else {
        ui::ok(what);
    }
    Ok(())
}

/// The work of `clean`, with the lock already held. Returns files and bytes.
fn prune_cache(cfg: &Config, root: &Path, installed: &[pkginfo::Package], keep: usize, dry_run: bool) -> Result<(usize, u64)> {
    let installed: std::collections::HashMap<&str, &str> = installed.iter().map(|p| (p.name.as_str(), p.version.as_str())).collect();
    let dir = in_root(root, &cfg.cache_dir);
    let mut by_name: BTreeMap<String, Vec<fetch::Cached>> = BTreeMap::new();
    let mut doomed: Vec<PathBuf> = vec![];
    for c in fetch::cache_index(cfg, root).into_iter().filter(|c| c.path.starts_with(&dir)) {
        by_name.entry(c.name.clone()).or_default().push(c);
    }
    for (name, mut list) in by_name {
        list.sort_by(|a, b| version::vercmp(&b.version, &a.version));
        let current = installed.get(name.as_str()).copied();
        let mut older_kept = 0;
        for c in list {
            if Some(c.version.as_str()) == current {
                continue;
            }
            // Versions newer than the installed one (not installed yet) stay too.
            if current.is_some_and(|cur| version::vercmp(&c.version, cur).is_gt()) {
                continue;
            }
            // Removed packages get the same `keep`: undo fetches from forge what isn't here.
            let limit = keep;
            if older_kept < limit {
                older_kept += 1;
                continue;
            }
            doomed.push(c.path);
        }
    }
    if let Ok(rd) = std::fs::read_dir(&dir) {
        doomed.extend(rd.flatten().map(|e| e.path()).filter(|p| p.extension().is_some_and(|e| e == "part")));
    }
    let mut freed = 0u64;
    for p in &doomed {
        freed += p.metadata().map(|m| m.len()).unwrap_or(0);
        if !dry_run {
            std::fs::remove_file(p)?;
            let _ = std::fs::remove_file(format!("{}.sig", p.display()));
        }
    }
    Ok((doomed.len(), freed))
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

/// `native check`: each package's files against its record, and with
/// `full` against its package file. Exits non-zero when something's off.
fn check(cli: &Cli, names: &[String], full: bool) -> Result<()> {
    use native_core::check::{Problem, check as check_pkg, package_file};
    let cfg = Config::load_in(&cli.root, &cli.config)?;
    let db = Db::open(&cli.db)?;
    let pkgs: Vec<pkginfo::Package> = if names.is_empty() {
        db.packages()?.iter().filter_map(|p| db.package(&p.name).transpose()).collect::<Result<_>>()?
    } else {
        names.iter().map(|n| db.package(n)?.ok_or_else(|| anyhow::anyhow!("{n} is not installed"))).collect::<Result<_>>()?
    };
    let (mut bad, mut uncached, mut configs, mut unreadable) = (0, vec![], 0, 0);
    for p in &pkgs {
        let file = if full {
            let f = package_file(&cfg, &cli.root, p);
            if f.is_none() {
                uncached.push(p.name.clone());
            }
            f
        } else {
            None
        };
        let problems = check_pkg(&cfg, &cli.root, p, file.as_deref())?;
        let real: Vec<&Problem> = problems.iter().filter(|x| !matches!(x, Problem::Config(_) | Problem::Unreadable(_))).collect();
        configs += problems.iter().filter(|x| matches!(x, Problem::Config(_))).count();
        unreadable += problems.iter().filter(|x| matches!(x, Problem::Unreadable(_))).count();
        let problems: Vec<&Problem> = problems.iter().filter(|x| !matches!(x, Problem::Unreadable(_))).collect();
        if real.is_empty() && !(full && problems.iter().any(|x| matches!(x, Problem::Config(_))) && names.len() == 1) {
            continue;
        }
        bad += usize::from(!real.is_empty());
        out!("{} {}", ui::b(&p.name), ui::d(&p.version));
        for x in problems {
            match x {
                Problem::Missing(f) => out!("   {} {f}", ui::c(ui::RED, "missing ")),
                Problem::Changed(f) => out!("   {} {f}", ui::c(ui::YELLOW, "changed ")),
                Problem::Mode(f, have, want) => out!("   {} {f}  {}", ui::c(ui::YELLOW, "mode    "), ui::d(format!("{have:o}, package has {want:o}"))),
                Problem::Kind(f) => out!("   {} {f}", ui::c(ui::RED, "not the same kind of file:")),
                Problem::Link(f, have, want) => out!("   {} {f}  {}", ui::c(ui::YELLOW, "link    "), ui::d(format!("→ {have}, package has → {want}"))),
                Problem::Config(f) => out!("   {} {f}", ui::d("your config")),
                Problem::Unreadable(_) => {}
            }
        }
    }
    if !uncached.is_empty() {
        let few = uncached.iter().take(6).cloned().collect::<Vec<_>>().join(" ");
        let more = if uncached.len() > 6 { format!(" and {} more", uncached.len() - 6) } else { String::new() };
        ui::warn(format!("{} not in the package cache, so only checked for missing files: {few}{more}", uncached.len()));
    }
    if unreadable > 0 {
        ui::warn(format!("{unreadable} files couldn't be looked at without root; sudo checks them too"));
    }
    out!("");
    let summary = format!("{} {} checked{}", pkgs.len(), if pkgs.len() == 1 { "package" } else { "packages" }, if configs > 0 { format!(" · {configs} configs you changed") } else { String::new() });
    if bad == 0 {
        ui::section("All good", &summary);
        Ok(())
    } else {
        ui::section(&format!("{bad} with problems"), &summary);
        std::process::exit(1)
    }
}

/// A search term matches anywhere in the name, but only at the start of a
/// word in the description ("obs" finds obs-studio, not every "jobs").
fn search_match(name: &str, description: &str, term: &str) -> bool {
    name.to_lowercase().contains(term) || description.to_lowercase().split(|c: char| !c.is_alphanumeric()).any(|w| w.starts_with(term))
}

#[cfg(test)]
mod tests {
    use super::project_name;

    #[test]
    fn a_project_page_names_its_package() {
        assert_eq!(project_name("https://github.com/sharkdp/hexyl").as_deref(), Some("hexyl"));
        assert_eq!(project_name("https://github.com/sharkdp/hexyl.git").as_deref(), Some("hexyl"));
        assert_eq!(project_name("https://pypi.org/project/Black/").as_deref(), Some("black"));
        assert_eq!(project_name("https://gitlab.com/group/tool/-/tree/main").as_deref(), Some("tool"));
        assert_eq!(project_name("https://crates.io/crates/ripgrep?x=1").as_deref(), Some("ripgrep"));
        assert_eq!(project_name("https://example.org/"), None);
    }
}
