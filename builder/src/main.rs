mod buildfile;
mod run;
mod settings;
mod source;

use anyhow::Result;
use clap::{Parser, Subcommand};
use std::path::PathBuf;

#[derive(Parser)]
#[command(name = "native-build", version, about = "Builds a package from its build file")]
struct Cli {
    #[command(subcommand)]
    cmd: Cmd,
}

#[derive(Subcommand)]
enum Cmd {
    /// Print what a build file says: its fields, then each package's own
    Info {
        /// The build file, or the directory it is in
        #[arg(default_value = ".")]
        path: PathBuf,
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
        #[arg(long, value_name = "FILE", default_value = "/etc/native.toml")]
        config: PathBuf,
        /// Nothing is downloaded or updated
        #[arg(long)]
        offline: bool,
        /// Leave check() out
        #[arg(long)]
        no_check: bool,
        /// The functions run without a sandbox of their own (the caller confines the build)
        #[arg(long)]
        no_sandbox: bool,
        /// Print every file of each built package
        #[arg(long)]
        list: bool,
        #[arg(long, default_value = std::env::consts::ARCH)]
        arch: String,
    },
}

fn main() {
    if let Err(e) = run() {
        eprintln!("native-build: {e:#}");
        std::process::exit(1);
    }
}

fn run() -> Result<()> {
    match Cli::parse().cmd {
        Cmd::Info { path, arch } => {
            let file = if path.is_dir() { path.join("PKGBUILD") } else { path };
            let b = buildfile::read(&file, &arch)?;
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
            let file = if path.is_dir() { path.join("PKGBUILD") } else { path };
            let b = buildfile::read(&file, &arch)?;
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
        Cmd::Build { path, sources, work, config, offline, no_check, no_sandbox, list, arch } => {
            let file = if path.is_dir() { path.join("PKGBUILD") } else { path }.canonicalize()?;
            let b = buildfile::read(&file, &arch)?;
            let dir = file.parent().unwrap().to_path_buf();
            let cache = sources.unwrap_or_else(|| dir.clone());
            let place = source::Place { dir: &dir, cache: &cache };
            if !offline {
                source::fetch(&b, &arch, &place, false)?;
            }
            source::verify(&b, &arch, &place)?;
            let settings = settings::Settings::load(&config)?;
            let work = work.unwrap_or_else(|| dir.clone());
            std::fs::create_dir_all(&work)?;
            let build = run::Build { file: &file, b: &b, arch: &arch, settings: &settings, work: work.canonicalize()?, check: !no_check, sandbox: !no_sandbox };
            build.lay_out(&place)?;
            build.run()?;
            for (name, _) in &b.packages {
                println!("{name}: built in {}", build.pkg(name).display());
                if list {
                    println!("{}", build.listing(name)?);
                }
            }
            Ok(())
        }
    }
}
