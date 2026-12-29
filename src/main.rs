//! `cargo-cachew` skips Cargo tasks (tests, lints, builds) whose inputs did not change.

use std::{env, ffi::OsString, process::ExitCode};

use clap::Parser as _;

use crate::{
    cli::{Cli, Command},
    config::Config,
    store::Local,
};

mod affected;
mod cli;
mod config;
mod edit;
mod embedded;
mod entry;
mod exec;
mod hook;
mod included;
mod junit;
mod key;
mod manifest;
mod objects;
mod once;
mod reach;
mod run;
mod sandbox;
mod store;
mod summary;
mod task;
#[cfg(test)]
mod test;
mod workspace;

fn main() -> ExitCode {
    if let Some(code) = hook::run_if_hook() {
        return code;
    }
    match real_main() {
        Ok(true) => ExitCode::SUCCESS,
        Ok(false) => ExitCode::FAILURE,
        Err(error) => {
            eprintln!("error: {error:#}");
            ExitCode::FAILURE
        }
    }
}

/// Returns whether every task succeeded.
fn real_main() -> anyhow::Result<bool> {
    let cli = Cli::parse_from(strip_cargo_subcommand(env::args_os()));
    match cli.command {
        Command::Run(args) => run::run(&args),
        Command::Why(args) => run::why(&args),
        Command::Affected(args) => affected::list(&args),
        Command::Gc { max_size_mb } => {
            let removed = local_cache()?
                .gc(max_size_mb.map_or_else(|| store::max_size_mb(&config()?), Ok)?)?;
            eprintln!("removed {removed} cache entries");
            Ok(true)
        }
        Command::Clean => {
            local_cache()?.clean()?;
            Ok(true)
        }
        Command::Dir => {
            println!("{}", local_cache()?.root().display());
            Ok(true)
        }
    }
}

/// The configuration of the current workspace, or the defaults outside of one.
fn config() -> anyhow::Result<Config> {
    workspace::find_root().map_or_else(|| Ok(Config::default()), |root| Config::load(&root))
}

fn local_cache() -> anyhow::Result<Local> {
    let root = workspace::find_root().unwrap_or_default();
    Ok(Local::new(Local::path(&config()?, &root)?))
}

/// Cargo invokes plugins as `cargo-cachew cachew <args>`; drop the repeated name.
fn strip_cargo_subcommand(args: impl Iterator<Item = OsString>) -> Vec<OsString> {
    let mut args: Vec<_> = args.collect();
    if args.get(1).is_some_and(|arg| arg == "cachew") {
        args.remove(1);
    }
    args
}
