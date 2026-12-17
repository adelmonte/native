mod buildfile;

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
    }
}
