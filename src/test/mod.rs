//! Unit tests. The end-to-end tests are in `tests/e2e`.

use std::ffi::OsString;

use clap::{ColorChoice, CommandFactory as _};

use crate::cli::Cli;

mod test_config;
mod test_edit;
mod test_embedded;
mod test_entry;
mod test_exec;
mod test_hook;
mod test_included;
mod test_key;
mod test_local;
mod test_manifest;
mod test_once;
mod test_sandbox;
mod test_summary;
mod test_task;

#[test]
fn cargo_subcommand_is_stripped() {
    let args = |args: &[&str]| args.iter().map(OsString::from).collect::<Vec<_>>();
    for given in [
        &["cargo-cachew", "cachew", "run", "cachew"][..],
        &["cargo-cachew", "run", "cachew"],
    ] {
        let stripped = crate::strip_cargo_subcommand(args(given).into_iter());
        assert_eq!(stripped, args(&["cargo-cachew", "run", "cachew"]));
    }
}

fn snapshot_help(command: clap::Command, name: &str) {
    let mut command = command.color(ColorChoice::Never).version("0.0.0");
    insta::assert_snapshot!(name, command.render_long_help().to_string());
    for subcommand in command.get_subcommands() {
        if subcommand.get_name() != "help" {
            let name = format!("{name}-{}", subcommand.get_name());
            snapshot_help(subcommand.clone(), &name);
        }
    }
}

#[test]
fn help_is_unchanged() {
    snapshot_help(Cli::command(), "cargo_cachew");
}
