mod buildfile;
mod busnames;
mod pack;
mod run;
mod services;
mod settings;
mod source;

use anyhow::{Context, Result};
use clap::{Parser, Subcommand};
use std::path::PathBuf;

#[derive(Parser)]
#[command(name = "package-build", version, about = "Builds a package from its build file")]
struct Cli {
    /// Build or read it with these of its choices, and without those with a
    /// `-`: --choose "x11 -pulse". Over $CHOICES, and `choices` in the config
    #[arg(long, value_name = "NAMES", global = true, allow_hyphen_values = true)]
    choose: Option<String>,
    #[command(subcommand)]
    cmd: Cmd,
}

#[derive(Subcommand)]
enum Cmd {
    /// Print what a build file says: its fields, then each package's own; or what a package file says of itself
    Info {
        /// The build file, the directory it is in, or a package file
        #[arg(default_value = ".")]
        path: PathBuf,
        /// As it is for a first build (see build --bootstrap)
        #[arg(long)]
        bootstrap: bool,
        /// The architecture to read it for
        #[arg(long, default_value = std::env::consts::ARCH)]
        arch: String,
    },
    /// Fetch a build file's sources and check them against its checksums and keys
    Fetch {
        /// The build file, or the directory it is in
        #[arg(default_value = ".")]
        path: PathBuf,
        /// Where fetched sources are kept
        #[arg(long, value_name = "DIR")]
        sources: Option<PathBuf>,
        /// Only check what is already there: nothing is downloaded or updated
        #[arg(long)]
        offline: bool,
        #[arg(long, default_value = std::env::consts::ARCH)]
        arch: String,
    },
    /// Build: fetch and check the sources, then run the build file's functions
    Build {
        /// The build file, or the directory it is in
        #[arg(default_value = ".")]
        path: PathBuf,
        /// Where fetched sources are kept
        #[arg(long, value_name = "DIR")]
        sources: Option<PathBuf>,
        /// Where the build happens (src/ and pkg/ are made new in it)
        #[arg(long, value_name = "DIR")]
        work: Option<PathBuf>,
        /// The config file whose [build] section has the flags
        #[arg(long, value_name = "FILE", default_value = "/etc/package-build.toml")]
        config: PathBuf,
        /// Nothing is downloaded or updated
        #[arg(long)]
        offline: bool,
        /// Leave check() out
        #[arg(long)]
        no_check: bool,
        /// A first build, for packages that need each other: without what the
        /// build file's bootstrap_without names and without check(), with
        /// BOOTSTRAP=1 for its functions. The package says so of itself
        #[arg(long)]
        bootstrap: bool,
        /// The functions run without a sandbox of their own (the caller confines the build)
        #[arg(long)]
        no_sandbox: bool,
        /// Print every file of each built package
        #[arg(long)]
        list: bool,
        /// Where the package files go
        #[arg(long, value_name = "DIR")]
        out: Option<PathBuf>,
        /// Only one half: `build` stops after check(), `package` runs the
        /// package functions and packs, on what `build` left in the work directory
        #[arg(long, value_name = "HALF")]
        only: Option<String>,
        /// The package functions run as this process is: for a caller that
        /// already made it root over a range of user ids
        #[arg(long)]
        as_root: bool,
        #[arg(long, default_value = std::env::consts::ARCH)]
        arch: String,
    },
    /// Fetch the sources and print the checksum arrays they give
    Sums {
        #[arg(default_value = ".")]
        path: PathBuf,
        /// Where fetched sources are kept (default: beside the build file)
        #[arg(long, value_name = "DIR")]
        sources: Option<PathBuf>,
        #[arg(long, default_value = std::env::consts::ARCH)]
        arch: String,
    },
    /// Print the version: what pkgver() gives on the fetched sources, or pkgver as written
    Pkgver {
        #[arg(default_value = ".")]
        path: PathBuf,
        /// Where fetched sources are kept (default: beside the build file)
        #[arg(long, value_name = "DIR")]
        sources: Option<PathBuf>,
        /// Where the sources are laid out (src/ is made new in it)
        #[arg(long, value_name = "DIR")]
        work: Option<PathBuf>,
        #[arg(long, value_name = "FILE", default_value = "/etc/package-build.toml")]
        config: PathBuf,
        /// Nothing is downloaded or updated
        #[arg(long)]
        offline: bool,
        /// pkgver() runs without a sandbox of its own (the caller confines it)
        #[arg(long)]
        no_sandbox: bool,
        #[arg(long, default_value = std::env::consts::ARCH)]
        arch: String,
    },
    /// Print a hook in the alpm-hooks format as the .toml hook native reads
    Hook {
        file: PathBuf,
    },
    /// Print the names bus-daemon would get for a package's files in a folder,
    /// from its policies for dbus-daemon, and the services made to start them
    Busnames {
        dir: PathBuf,
        /// Write them there instead, the names as NAME.toml
        #[arg(long, value_name = "NAME")]
        write: Option<String>,
    },
    /// Print what an init-sv service file becomes for dinit, OpenRC, runit, s6 and systemd
    Services {
        /// The service file
        file: PathBuf,
        /// Write the files under this directory instead
        dir: Option<PathBuf>,
        /// Only for this init (can be given more than once)
        #[arg(long, value_name = "INIT")]
        init: Vec<String>,
        /// It's one of a user's own services, not the system's
        #[arg(long)]
        user: bool,
        /// The config file whose [build] section names the inits
        #[arg(long, value_name = "FILE", default_value = "/etc/package-build.toml")]
        config: PathBuf,
    },
    /// Tidy and pack one built package (run by `build`, as root over the private id range)
    #[command(hide = true)]
    Finish {
        path: PathBuf,
        name: String,
        #[arg(long)]
        work: PathBuf,
        #[arg(long)]
        out: PathBuf,
        #[arg(long)]
        config: PathBuf,
        #[arg(long)]
        arch: String,
        #[arg(long)]
        epoch: u64,
        #[arg(long)]
        split: bool,
        #[arg(long)]
        base: String,
        #[arg(long)]
        bootstrap: bool,
        /// What a first build was made without
        #[arg(long)]
        without: Vec<String>,
    },
}

fn main() {
    if let Err(e) = run() {
        eprintln!("package-build: {e:#}");
        std::process::exit(1);
    }
}

fn run() -> Result<()> {
    let Cli { cmd, choose } = Cli::parse();
    let choose = choose.unwrap_or_default().replace(',', " ");
    let config = match &cmd {
        Cmd::Build { config, .. } | Cmd::Pkgver { config, .. } => config.clone(),
        _ => "/etc/package-build.toml".into(),
    };
    let asked = [settings::Settings::load(&config).map(|s| s.choices.join(" ")).unwrap_or_default(), std::env::var("CHOICES").unwrap_or_default(), choose.clone()].join(" ");
    // SAFETY: nothing else runs in this process yet.
    unsafe { std::env::set_var("CHOICES", asked.trim()) };
    // `package-build info | head` ends quietly; a build isn't cut short by it.
    if !matches!(cmd, Cmd::Build { .. } | Cmd::Finish { .. }) {
        // SAFETY: only this process's own signal disposition changes.
        unsafe { libc::signal(libc::SIGPIPE, libc::SIG_DFL) };
    }
    match cmd {
        Cmd::Info { path, bootstrap: _, arch: _ } if path.is_file() && path.to_string_lossy().ends_with(".native.tar.zst") => {
            print!("{}", pack::describe(&path)?);
            Ok(())
        }
        Cmd::Info { path, bootstrap, arch } => {
            let file = buildfile::named(path);
            let mut b = buildfile::read(&file, &arch, true, bootstrap)?;
            b.has_choices(&choose)?;
            if bootstrap {
                b.first()?;
            }
            println!("pkgbase = {}", b.base);
            for (k, v) in &b.fields {
                println!("\t{k} = {v}");
            }
            for (name, fields) in &b.packages {
                println!("\npkgname = {name}");
                for (k, v) in fields {
                    println!("\t{k} = {v}");
                }
            }
            Ok(())
        }
        Cmd::Fetch { path, sources, offline, arch } => {
            let file = buildfile::named(path);
            let b = buildfile::read(&file, &arch, true, false)?;
            let dir = file.canonicalize()?.parent().unwrap().to_path_buf();
            let cache = sources.unwrap_or_else(|| dir.clone());
            let place = source::Place { dir: &dir, cache: &cache };
            if !offline {
                source::fetch(&b, &arch, &place, true)?;
            }
            source::verify(&b, &arch, &place)?;
            println!("{}: {} sources fetched and checked", b.base, source::sources(&b, &arch)?.len());
            Ok(())
        }
        Cmd::Build { path, sources, work, config, offline, no_check, bootstrap, no_sandbox, list, out, only, as_root, arch } => {
            let file = buildfile::named(path).canonicalize()?;
            let mut b = buildfile::read(&file, &arch, !no_sandbox, bootstrap)?;
            b.has_choices(&choose)?;
            let without = b.without();
            if bootstrap {
                b.first()?;
            }
            let dir = file.parent().unwrap().to_path_buf();
            let cache = sources.unwrap_or_else(|| dir.clone());
            let place = source::Place { dir: &dir, cache: &cache };
            let (first, second) = match only.as_deref() {
                None => (true, true),
                Some("build") => (true, false),
                Some("package") => (false, true),
                Some(other) => anyhow::bail!("--only takes build or package, not {other}"),
            };
            if first {
                if !offline {
                    source::fetch(&b, &arch, &place, false)?;
                }
                source::verify(&b, &arch, &place)?;
            }
            let settings = settings::Settings::load(&config)?;
            let work = work.unwrap_or_else(|| dir.clone());
            std::fs::create_dir_all(&work)?;
            let build = run::Build { file: &file, b: &b, arch: &arch, settings: &settings, work: work.canonicalize()?, check: !no_check && !bootstrap, bootstrap, sandbox: !no_sandbox, is_root: as_root };
            if first {
                build.lay_out(&place)?;
                build.build()?;
            }
            if !second {
                return Ok(());
            }
            if build.work.join("bootstrap").exists() != bootstrap {
                anyhow::bail!("--bootstrap goes with both halves of a build or neither");
            }
            build.package()?;
            let out = out.unwrap_or_else(|| dir.clone());
            let epoch = build.epoch();
            for (name, _) in &b.packages {
                let mut finish = build.root();
                finish.arg(std::env::current_exe()?).arg("finish").arg(&file).arg(name);
                finish.arg("--work").arg(&build.work).arg("--out").arg(&out).arg("--config").arg(&config).args(["--arch", &arch, "--base", &b.base, "--epoch", &epoch.to_string()]);
                if bootstrap {
                    finish.arg("--bootstrap").args(without.iter().flat_map(|w| ["--without", w]));
                }
                if b.packages.len() > 1 {
                    finish.arg("--split");
                }
                if !finish.status()?.success() {
                    anyhow::bail!("{name} couldn't be packed");
                }
                if list {
                    println!("{}", build.listing(name)?);
                }
            }
            Ok(())
        }
        Cmd::Sums { path, sources, arch } => {
            let file = buildfile::named(path).canonicalize()?;
            let b = buildfile::read(&file, &arch, true, false)?;
            let dir = file.parent().unwrap().to_path_buf();
            let cache = sources.unwrap_or_else(|| dir.clone());
            let place = source::Place { dir: &dir, cache: &cache };
            source::fetch(&b, &arch, &place, true)?;
            print!("{}", source::new_sums(&b, &arch, &place)?);
            Ok(())
        }
        Cmd::Pkgver { path, sources, work, config, offline, no_sandbox, arch } => {
            let file = buildfile::named(path).canonicalize()?;
            let b = buildfile::read(&file, &arch, !no_sandbox, false)?;
            if !b.functions.iter().any(|f| f == "pkgver") {
                println!("{}", b.get("pkgver").unwrap_or_default());
                return Ok(());
            }
            let dir = file.parent().unwrap().to_path_buf();
            let cache = sources.unwrap_or_else(|| dir.clone());
            let place = source::Place { dir: &dir, cache: &cache };
            if !offline {
                source::fetch(&b, &arch, &place, true)?;
            }
            let settings = settings::Settings::load(&config)?;
            let work = work.unwrap_or_else(|| dir.clone());
            std::fs::create_dir_all(&work)?;
            let build = run::Build { file: &file, b: &b, arch: &arch, settings: &settings, work: work.canonicalize()?, check: false, bootstrap: false, sandbox: !no_sandbox, is_root: false };
            build.lay_out(&place)?;
            println!("{}", build.pkgver()?);
            Ok(())
        }
        Cmd::Hook { file } => {
            print!("{}", pack::hook_toml(&std::fs::read_to_string(&file)?).with_context(|| file.display().to_string())?);
            Ok(())
        }
        Cmd::Busnames { dir, write } => {
            if let Some(name) = write {
                return busnames::add(&dir, &name);
            }
            for (path, text) in busnames::files(&dir, "NAME")?.into_iter().chain(busnames::session_files(&dir, "NAME")?) {
                println!("==> /{path}\n{text}");
            }
            Ok(())
        }
        Cmd::Services { file, dir, init, user, config } => {
            // With none set, show what every init would get.
            let set = settings::Settings::load(&config)?.service_inits;
            let inits = if !init.is_empty() { init } else if set.is_empty() { services::INITS.map(String::from).to_vec() } else { set };
            services::show(&file, dir.as_deref(), &inits, user)
        }
        Cmd::Finish { path, name, work, out, config, arch, epoch, split: _, base, bootstrap, without } => {
            let settings = settings::Settings::load(&config)?;
            let mut meta = pack::Meta::read(&work.join("meta").join(&name))?;
            if bootstrap {
                meta.first(&without);
            }
            let dir = work.join("pkg").join(&name);
            let own: Vec<String> = meta.all("options").into_iter().map(String::from).collect();
            let own: Vec<&str> = own.iter().map(String::as_str).collect();
            // With debug_packages, a package built with the debug option
            // gets a second one holding what strip took out.
            let symbols = (settings.debug_packages && settings.on(&own, "debug")).then(|| work.join("pkg").join(format!("{name}-debug")));
            if let Some(d) = &symbols {
                let _ = std::fs::remove_dir_all(d);
            }
            pack::tidy(&dir, &settings, &own, symbols.as_deref())?;
            for f in services::add(&dir, settings.inits(&own))? {
                meta.add("backup", &f);
            }
            // After those: its services are for init-sv alone.
            if settings.bus_names(&own) {
                busnames::add(&dir, &name)?;
            }
            let p = pack::Pack { name: &name, base: &base, meta: &meta, arch: &arch, dir: &dir, start: path.parent().unwrap(), build_file: &path, out: &out, settings: &settings, epoch };
            println!("{}", p.pack()?.display());
            if let Some(d) = symbols.filter(|d| d.is_dir()) {
                let (name, meta) = (format!("{name}-debug"), meta.debug(&name));
                let p = pack::Pack { name: &name, base: &base, meta: &meta, arch: &arch, dir: &d, start: path.parent().unwrap(), build_file: &path, out: &out, settings: &settings, epoch };
                println!("{}", p.pack()?.display());
            }
            Ok(())
        }
    }
}
