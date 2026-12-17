mod buildfile;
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
    }
}
