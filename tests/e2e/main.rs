//! Runs the real binary, with the real Cargo, on small temporary workspaces.

mod config;
mod inputs;
mod nextest;
mod own_repository;
mod remote;
mod reports;
mod sandbox;
mod shared_runs;
mod support;
mod tasks;
#[cfg(target_os = "macos")]
mod test_cases;
