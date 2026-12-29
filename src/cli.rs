use clap::{Args, Parser, Subcommand};

/// Skip Cargo tasks whose inputs did not change.
#[derive(Debug, Parser)]
#[command(name = "cargo cachew", bin_name = "cargo cachew", version)]
pub struct Cli {
    #[command(subcommand)]
    pub command: Command,
}

#[derive(Debug, Subcommand)]
pub enum Command {
    /// Run tasks for workspace packages, reusing cached successes
    Run(RunArgs),
    /// Show the inputs of a task that changed since its last success
    Why(WhyArgs),
    /// List the packages that changed since a commit, including those that depend on them
    Affected(AffectedArgs),
    /// Delete the least recently used local entries above a size limit
    Gc {
        /// Overrides the configured limit
        #[arg(long)]
        max_size_mb: Option<u64>,
    },
    /// Delete all local entries
    Clean,
    /// Print the local cache directory
    Dir,
}

#[derive(Debug, Default, Args)]
#[expect(clippy::struct_excessive_bools, reason = "independent CLI flags")]
pub struct RunArgs {
    /// Tasks to run: test, nextest, clippy, check, build, or one defined in
    /// `.cachew.toml`
    #[arg(required = true)]
    pub tasks: Vec<String>,
    /// Only run for these packages (default: all workspace members)
    #[arg(short, long)]
    pub package: Vec<String>,
    /// Skip these packages
    #[arg(long)]
    pub exclude: Vec<String>,
    /// Run everything, and refresh the cache with the results
    #[arg(long, conflicts_with_all = ["verify", "dry_run"])]
    pub force: bool,
    /// Re-run cached tasks and fail if a cached success no longer succeeds
    #[arg(long, conflicts_with = "dry_run")]
    pub verify: bool,
    /// Run all tests and find files of the workspace that they use, but that are not part of the
    /// key. Fails if there are any. Needs strace on Linux
    #[arg(long, conflicts_with_all = ["force", "verify", "dry_run"])]
    pub sandbox: bool,
    /// Add the files that --sandbox finds to `.cachew.toml`
    #[arg(long, requires = "sandbox")]
    pub write: bool,
    /// Skip packages that did not change since a commit, also if they are not cached
    #[arg(long)]
    pub affected: bool,
    /// The branch or commit to compare with. What counts is where the current branch left it
    /// (default: origin/HEAD)
    #[arg(long, requires = "affected", value_name = "COMMIT")]
    pub base: Option<String>,
    /// Show what would run, and why, without running it
    #[arg(long)]
    pub dry_run: bool,
    /// Test packages one by one, like `cargo test -p` for each. Builds less if few changed, but
    /// packages can miss dependency features that only others enable
    #[arg(long)]
    pub isolated: bool,
    /// Do not print the saved output of cached tasks
    #[arg(long)]
    pub no_replay: bool,
    /// Extra arguments for the task's command (requires a single task)
    #[arg(last = true)]
    pub args: Vec<String>,
}

#[derive(Debug, Args)]
pub struct WhyArgs {
    /// The task
    pub task: String,
    /// The package, unless the task runs once for all of them
    pub name: Option<String>,
    /// List all inputs with their hashes
    #[arg(long)]
    pub inputs: bool,
    /// The packages of the run that this is about, like for `run` (default: all)
    #[arg(short, long)]
    pub package: Vec<String>,
    /// Packages that the run skips
    #[arg(long)]
    pub exclude: Vec<String>,
    /// For a run with --isolated
    #[arg(long)]
    pub isolated: bool,
    /// Extra arguments of the run
    #[arg(last = true)]
    pub args: Vec<String>,
}

#[derive(Debug, Args)]
pub struct AffectedArgs {
    /// The branch or commit to compare with. What counts is where the current branch left it
    /// (default: origin/HEAD)
    #[arg(long, value_name = "COMMIT")]
    pub base: Option<String>,
    /// Print a JSON list, for example for the job matrix of a CI workflow
    #[arg(long)]
    pub json: bool,
}
