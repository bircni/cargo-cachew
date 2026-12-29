//! Runs the real binary, with the real Cargo, on small temporary workspaces.

mod affected;
mod config;
mod inputs;
mod nextest;
mod once;
mod own_repository;
mod remote;
mod reports;
mod sandbox;
mod shared_runs;
mod support;
mod tasks;
mod test_cases;
mod why;
